// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
//! IPv4 loopback UDP delivery. A connected endpoint wins over a wildcard listener.

use alloc::{
    collections::{btree_map::BTreeMap, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::Waker;
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};

use crate::{sync::mutex::SpinLock, syscall::SysError, utils::ring_buffer::copy_segment};

use super::{addr::LOCAL_IPV4, raw, socket::SocketWaiters, RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK};

#[cfg(not(feature = "smp"))]
use {
    crate::{config::PAGE_SIZE, mm::{UserSliceRaw, UserVmSpace}, utils::page_stream::{DeliveredTail,LastRun,PageRun}},
};

const RX_BYTES: usize = 512 * 1024;
const RX_DATAGRAMS: usize = 512;

#[derive(Clone, Copy)]
pub(super) struct Reuse {
    pub addr: bool,
    pub port: bool,
}

impl Reuse {
    fn compatible(self, other: Self) -> bool {
        (self.addr && other.addr) || (self.port && other.port)
    }
}

struct Binding {
    queue: Weak<Inbox>,
    local: IpListenEndpoint,
    peer: Option<IpEndpoint>,
    reuse: Reuse,
}

const INLINE_DGRAM_CAP: usize = 64;
// Separate small and bulk datagrams. Retain at most 128 + 256 KiB per
// inbox and only after the payload was consumed by its reader.
const BULK_SIZE: usize = 65536;
const BULK_COUNT: usize = 4;
const RECYCLE_SIZE: usize = 2048;
const RECYCLE_COUNT: usize = 64;

// Keep payloads naturally aligned even after moving into VecDeque.
#[repr(align(8))]
struct InlineBytes([u8; INLINE_DGRAM_CAP]);

impl Default for InlineBytes {
    fn default() -> Self { Self([0; INLINE_DGRAM_CAP]) }
}

// Keep the frequently modified leading page separate. COW protects
// the rest, including a partial last page. The last page is never mapped
// to the receiver. Its logical byte count is private to this datagram.
#[cfg(not(feature = "smp"))]
struct PagePacket {
    head: Vec<u8>,
    body: Arc<PageRun>,
    len: usize,
}

#[cfg(not(feature = "smp"))]
impl PagePacket {
    fn snapshot(vm: &mut UserVmSpace, ptr: usize, len: usize,
        spare: Option<Vec<u8>>, previous: Option<Arc<PageRun>>) -> Option<Self> {
        use hal::constant::{Constant, ConstantsHal};
        let covered = len.next_multiple_of(PAGE_SIZE);
        if covered > Constant::USER_ADDR_SPACE.end.checked_sub(ptr)? {
            return None;
        }
        let mut head = spare.unwrap_or_default();
        if head.len() != PAGE_SIZE {
            head.try_reserve_exact(PAGE_SIZE).ok()?;
            head.resize(PAGE_SIZE, 0);
        }
        {
            let src = UserSliceRaw::new(ptr as *const u8, PAGE_SIZE).ensure_read(vm)?;
            crate::utils::copy_resident(&mut head, src.to_ref());
        }
        // No borrow survives a PTE update. Only resident, private,
        // validated pages enter the run. A miss uses ordinary copy I/O.
        let size = covered - PAGE_SIZE;
        let body = match previous {
            Some(run) if run.matches(vm, ptr + PAGE_SIZE, size) => run,
            _ => Arc::try_new(PageRun::capture(vm, ptr + PAGE_SIZE, size)?).ok()?,
        };
        Some(Self { head, body, len })
    }

    fn copy_to(&self, dst: &mut [u8]) -> usize {
        let len = dst.len().min(self.len);
        let first = len.min(PAGE_SIZE);
        crate::utils::copy_resident(&mut dst[..first], &self.head[..first]);
        if len > first {
            self.body.copy_to(0, &mut dst[first..len]);
        }
        len
    }
}

enum DatagramData {
    Inline { len: u8, buf: InlineBytes },
    Heap(Vec<u8>),
    #[cfg(not(feature = "smp"))]
    Pages(PagePacket),
}

impl DatagramData {
    #[inline]
    fn from_slice(src: &[u8], spare: &mut Vec<Vec<u8>>) -> Self {
        if src.len() <= INLINE_DGRAM_CAP {
            let mut buf = InlineBytes([0; INLINE_DGRAM_CAP]);
            crate::utils::fast_copy(&mut buf.0[..src.len()], src);
            Self::Inline { len: src.len() as u8, buf }
        } else {
            let mut v = if src.len() > RECYCLE_SIZE && src.len() <= BULK_SIZE {
                spare.pop().unwrap_or_default()
            } else {
                Vec::new()
            };
            if v.len() == src.len() {
                crate::utils::fast_copy(&mut v, src);
            } else {
                // Avoid geometric growth when a stream changes packet size.
                v.clear();
                v.reserve_exact(src.len());
                v.extend_from_slice(src);
            }
            Self::Heap(v)
        }
    }

    #[inline]
    fn copy_to(&mut self, dst: &mut [u8]) -> usize {
        let src = match self {
            Self::Inline { len, buf } => &buf.0[..*len as usize],
            Self::Heap(b) => b,
            #[cfg(not(feature = "smp"))]
            Self::Pages(packet) => return packet.copy_to(dst),
        };
        let size = src.len().min(dst.len());
        crate::utils::fast_copy(&mut dst[..size], &src[..size]);
        size
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len as usize,
            Self::Heap(b) => b.len(),
            #[cfg(not(feature = "smp"))]
            Self::Pages(packet) => packet.len,
        }
    }
}

struct Datagram {
    source: IpEndpoint,
    data: DatagramData,
}

// Keep commonly sized packet buffers in their queue slots. Only the
// head/count move on dequeue. At most RECYCLE_COUNT buffers are allocated
// lazily, each with at most RECYCLE_SIZE bytes of reusable capacity.
// All inputs have already passed the 127.0.0.1 route check. Preserve
// the source port in each slot, not another copy of the IPv4/IPv6 enum.
struct PacketSlot {
    source_port: u16,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct PacketRing {
    slots: Vec<PacketSlot>,
    head: usize,
    used: usize,
}

impl PacketRing {
    #[inline]
    fn push(&mut self, source: IpEndpoint, data: &[u8]) {
        debug_assert!(self.used < RECYCLE_COUNT && data.len() <= RECYCLE_SIZE);
        let tail = (self.head + self.used) % RECYCLE_COUNT;
        if tail == self.slots.len() {
            self.slots.push(PacketSlot { source_port: source.port, bytes: Vec::new() });
        }
        let slot = &mut self.slots[tail];
        if slot.bytes.len() == data.len() {
            copy_segment(&mut slot.bytes, data);
        } else {
            slot.bytes.clear();
            slot.bytes.reserve_exact(data.len());
            slot.bytes.extend_from_slice(data);
        }
        slot.source_port = source.port;
        self.used += 1;
    }

    #[inline]
    fn pop(&mut self, dst: &mut [u8], cap: usize) -> Option<(usize, u16, usize)> {
        let slot = &self.slots[self.head];
        let len = slot.bytes.len();
        let n = len.min(cap);
        if n > dst.len() { return None; }
        copy_segment(&mut dst[..n], &slot.bytes[..n]);
        self.used -= 1;
        self.head = if self.used == 0 { 0 } else { (self.head + 1) % RECYCLE_COUNT };
        Some((n, slot.source_port, len))
    }
}

#[derive(Default)]
struct InboxState {
    // The source marks occupancy, even for a zero-byte message.
    // Always drain the inline head, then ring, then datagrams.
    first_source: Option<u16>,
    first_len: u8,
    first_data: InlineBytes,
    datagrams: VecDeque<Datagram>,
    ring: PacketRing,
    bulk: Vec<Vec<u8>>,
    // Up to one burst of head buffers, bounded independently
    // of retained full-datagram buffers. No live frames in the pool.
    #[cfg(not(feature = "smp"))]
    free_packets: [Option<Vec<u8>>; 8],
    #[cfg(not(feature = "smp"))]
    free_count: usize,
    #[cfg(not(feature = "smp"))]
    // At most one idle COW snapshot, charged against both global caps.
    last_body: LastRun,
    #[cfg(not(feature = "smp"))]
    tail: DeliveredTail,
    bytes: usize,
    reader: SocketWaiters,
    writer: SocketWaiters,
    hangup: SocketWaiters,
    shutdown: u8,
}

impl InboxState {
    #[inline]
    fn full(&self, len: usize) -> bool {
        self.shutdown & RCV_SHUTDOWN != 0
            || self.datagrams.len() + self.ring.used + usize::from(self.first_source.is_some()) >= RX_DATAGRAMS
            || len > RX_BYTES - self.bytes
    }

    // Keep the variable-size payload and deque growth off the inline
    // and short-packet paths.
    #[inline(never)]
    fn enqueue_general(&mut self, source: IpEndpoint, data: &[u8]) {
        let payload = DatagramData::from_slice(data, &mut self.bulk);
        self.datagrams.push_back(Datagram { source, data: payload });
    }

    #[inline]
    fn register_reader(&mut self, reader: &Waker) {
        if self.shutdown & RCV_SHUTDOWN == 0 {
            self.reader.register(reader);
        }
    }
}

pub(super) struct Inbox {
    state: SpinLock<InboxState>,
}

static PORTS: SpinLock<BTreeMap<u16, Vec<Binding>>> = SpinLock::new(BTreeMap::new());
static PORTS_GEN: AtomicU64 = AtomicU64::new(1);

// Every cache lookup first requires the loopback route. Binding
// changes (including connect and close) revoke via PORTS_GEN.
pub(super) struct PeerCache {
    gen: u64,
    dst_port: u16,
    inbox: Weak<Inbox>,
}

pub(super) fn port_in_use(port: u16) -> bool {
    PORTS.lock().contains_key(&port)
}

pub(super) fn register(
    queue: &Arc<Inbox>,
    local: IpListenEndpoint,
    reuse: Reuse,
) -> Result<(), SysError> {
    let mut ports = PORTS.lock();
    let bindings = ports.entry(local.port).or_default();
    if bindings.iter().any(|binding| {
        (local.addr.is_none() || binding.local.addr.is_none() || local.addr == binding.local.addr)
            && !reuse.compatible(binding.reuse)
    }) {
        return Err(SysError::EADDRINUSE);
    }
    bindings.push(Binding {
        queue: Arc::downgrade(queue),
        local,
        peer: None,
        reuse,
    });
    PORTS_GEN.fetch_add(1, Ordering::Release);
    Ok(())
}

pub(super) fn connect(queue: &Arc<Inbox>, port: u16, peer: IpEndpoint) {
    let mut ports = PORTS.lock();
    if let Some(binding) = ports.get_mut(&port).and_then(|bindings| {
        bindings
            .iter_mut()
            .find(|binding| core::ptr::eq(binding.queue.as_ptr(), Arc::as_ptr(queue)))
    }) {
        binding.peer = Some(peer);
        PORTS_GEN.fetch_add(1, Ordering::Release);
        // Datagrams queued before connect remain readable, as with the normal socket queue.
    }
}

pub(super) fn unregister(queue: &Arc<Inbox>, port: u16) {
    let mut ports = PORTS.lock();
    if let Some(bindings) = ports.get_mut(&port) {
        bindings.retain(|binding| !core::ptr::eq(binding.queue.as_ptr(), Arc::as_ptr(queue)));
        if bindings.is_empty() {
            ports.remove(&port);
        }
        PORTS_GEN.fetch_add(1, Ordering::Release);
    }
}

#[cfg(not(feature = "smp"))]
pub(super) fn deliver_pages(
    local: IpListenEndpoint, destination: IpEndpoint, cache: &SpinLock<Option<PeerCache>>,
    vm: &mut UserVmSpace, ptr: usize, len: usize,
) -> Option<usize> {
    if destination.port == 0 || destination.addr != LOCAL_IPV4
        || local.addr.is_some_and(|addr| addr != LOCAL_IPV4) || raw::observes_udp()
        || !(5 * PAGE_SIZE..=65507).contains(&len)
    {
        return None;
    }
    // A miss goes through the regular lookup, which fills the peer
    // cache and also handles unbound receivers and rebinding.
    let gen = PORTS_GEN.load(Ordering::Acquire);
    let queue = cache.lock().as_ref()
        .filter(|entry| entry.gen == gen && entry.dst_port == destination.port)?.inbox.upgrade()?;
    // With an established run, all operations needed by the common
    // burst case are non-faulting: the source head has already been
    // checked for read access and all following pages are still pinned.
    // Keep the queue guard until publication. A miss must release it
    // before the ordinary path can fault in a new source.
    let (spare, previous) = {
        let mut state = queue.state.lock();
        if state.full(len) {
            return None;
        }
        if state.free_count > 0 && state.datagrams.len() < state.datagrams.capacity()
            && vm.resident_input(ptr, PAGE_SIZE)
        {
            if let Some(Datagram { data: DatagramData::Pages(last), .. }) = state.datagrams.back() {
                let covered = len.next_multiple_of(PAGE_SIZE);
                if last.body.matches(vm, ptr + PAGE_SIZE, covered - PAGE_SIZE) {
                    let body = last.body.clone();
                    let idx = state.free_count - 1;
                    let mut head = state.free_packets[idx].take().unwrap();
                    state.free_count = idx;
                    // The VM lock spans verification and the entire copy.
                    // No mapping or permission changes occur on a hit.
                    let src = unsafe { core::slice::from_raw_parts(ptr as *const u8, PAGE_SIZE) };
                    crate::utils::copy_resident(&mut head, src);
                    state.datagrams.push_back(Datagram {
                        source: IpEndpoint::new(LOCAL_IPV4, local.port),
                        data: DatagramData::Pages(PagePacket { head, body, len }),
                    });
                    state.bytes += len;
                    let queued = state.bytes;
                    let reader = state.reader.take();
                    drop(state);
                    if let Some(w) = reader { w.wake(); }
                    return Some(queued);
                }
            }
        }
        state.datagrams.try_reserve(1).ok()?;
        let spare = if let Some(index) = state.free_count.checked_sub(1) {
            state.free_count = index;
            state.free_packets[index].take()
        } else { None };
        let previous = match state.datagrams.back().map(|d| &d.data) {
            Some(DatagramData::Pages(packet)) => Some(packet.body.clone()),
            None => state.last_body.take(),
            _ => None,
        };
        (spare, previous)
    };
    let packet = PagePacket::snapshot(vm, ptr, len, spare, previous)?;
    let mut state = queue.state.lock();
    // No other syscall runs on this single core between reservation
    // and publication. Recheck both limits for the ordinary drop case.
    if state.full(len) {
        return Some(RX_BYTES);
    }
    state.datagrams.push_back(Datagram {
        source: IpEndpoint::new(LOCAL_IPV4, local.port),
        data: DatagramData::Pages(packet),
    });
    state.bytes += len;
    let queued = state.bytes;
    let waker = state.reader.take();
    drop(state);
    if let Some(waker) = waker { waker.wake(); }
    Some(queued)
}

// The resident trap can only append to a previously allocated ring
// slot of the same size. A reader, slow queue, stale route or yield
// point is a side-effect-free miss. No Arc can die on this UP path:
// the upgraded inbox had another live owner before the upgrade.
#[cfg(not(feature = "smp"))]
pub(super) fn append_resident(source: u16, dst: u16, data: &[u8],
    cache: &SpinLock<Option<PeerCache>>, max_queued: usize) -> Option<()> {
    if raw::observes_udp()
        || !(INLINE_DGRAM_CAP + 1..=RECYCLE_SIZE).contains(&data.len()) { return None; }
    let gen = PORTS_GEN.load(Ordering::Acquire);
    let inbox = cache.lock().as_ref()
        .filter(|e| e.gen == gen && e.dst_port == dst)?.inbox.upgrade()?;
    let mut state = inbox.state.lock();
    if !matches!(&state.reader, SocketWaiters::Empty)
        || state.shutdown != 0 || state.bytes + data.len() >= max_queued
        || !state.datagrams.is_empty() || state.ring.used == RECYCLE_COUNT
        || !state.last_body.is_empty() || !state.tail.is_empty() { return None; }
    // Ring plus optional inline head is below both hard queue limits.
    let ring = &mut state.ring;
    let tail = (ring.head + ring.used) % RECYCLE_COUNT;
    let slot = ring.slots.get_mut(tail)?;
    if slot.bytes.len() != data.len() { return None; }
    crate::utils::copy_resident(&mut slot.bytes, data);
    slot.source_port = source;
    ring.used += 1;
    state.bytes += data.len();
    Some(())
}

#[inline]
pub(super) fn deliver_cached(
    local: IpListenEndpoint,
    destination: IpEndpoint,
    data: &[u8],
    cache: &SpinLock<Option<PeerCache>>,
) -> Option<usize> {
    if destination.addr != LOCAL_IPV4
        || local.addr.is_some_and(|addr| addr != LOCAL_IPV4)
        || raw::observes_udp()
    {
        return None;
    }
    let source = IpEndpoint::new(LOCAL_IPV4, local.port);
    let gen = PORTS_GEN.load(Ordering::Acquire);
    {
        let guard = cache.lock();
        if let Some(entry) = guard.as_ref() {
            if entry.gen == gen && entry.dst_port == destination.port {
                if let Some(queue) = entry.inbox.upgrade() {
                    drop(guard);
                    return Some(queue.enqueue(source, data));
                }
            }
        }
    }
    deliver_uncached(source, destination, gen, data, cache)
}

// Keep the binding-table walk and its temporary references out of
// the usual connected send path. Every bind/reconnect still invalidates
// the generation, and a dead receiver must pass through lookup again.
#[inline(never)]
fn deliver_uncached(source: IpEndpoint, destination: IpEndpoint, gen: u64,
    data: &[u8], cache: &SpinLock<Option<PeerCache>>) -> Option<usize> {
    let queue = {
        let ports = PORTS.lock();
        let Some(bindings) = ports.get(&destination.port) else {
            return None;
        };
        bindings
            .iter()
            .filter_map(|binding| {
                if binding
                    .local
                    .addr
                    .is_some_and(|addr| addr != destination.addr)
                    || binding.peer.is_some_and(|peer| peer != source)
                {
                    return None;
                }
                let priority = (binding.peer.is_some(), binding.local.addr.is_some());
                binding.queue.upgrade().map(|queue| (priority, queue))
            })
            .max_by_key(|(priority, _)| *priority)
            .map(|(_, queue)| queue)
    };
    if let Some(queue) = queue {
        *cache.lock() = Some(PeerCache {
            gen,
            dst_port: destination.port,
            inbox: Arc::downgrade(&queue),
        });
        return Some(queue.enqueue(source, data));
    }
    Some(0)
}

impl Inbox {
    pub(super) fn new() -> Self {
        Self {
            state: SpinLock::new(InboxState::default()),
        }
    }

    #[inline]
    pub(super) fn front_len(&self) -> Option<usize> {
        self.peek_or_arm(None)
    }

    // The queue and the pending reader change in one critical section.
    // With a waker, None means registration succeeded. A zero-length
    // result leaves the full receive path in charge.
    #[inline]
    pub(super) fn peek_or_arm(&self, reader: Option<&Waker>) -> Option<usize> {
        let mut state = self.state.lock();
        if state.first_source.is_some() {
            Some(state.first_len as usize)
        } else if state.ring.used != 0 {
            Some(state.ring.slots[state.ring.head].bytes.len())
        } else if let Some(packet) = state.datagrams.front() {
            Some(packet.data.len())
        } else {
            if let Some(w) = reader {
                // A shutdown uses the regular path like a zero-length
                // datagram: neither may be mistaken for a sleeping wait.
                if state.shutdown & RCV_SHUTDOWN != 0 { return Some(0); }
                state.register_reader(w);
            }
            None
        }
    }

    #[cfg(not(feature = "smp"))]
    pub(super) fn receive_pages(&self, vm: &mut UserVmSpace, ptr: usize, cap: usize) -> Option<usize> {
        // Repeated receivers normally have a writable header page.
        // Keep the queue locked while using its resident translation.
        // On a faultable edge, release the queue before entering the VM
        // fault path. No bytes have been consumed on a failed preflight.
        let mut state = self.state.lock();
        if state.first_source.is_some() || state.ring.used != 0 { return None; }
        let DatagramData::Pages(front) = &state.datagrams.front()?.data else { return None; };
        let len = front.len;
        if len > cap { return None; }
        let tail = len % PAGE_SIZE;
        let middle = len - PAGE_SIZE - tail;
        let head = match vm.resident_buffer(ptr, PAGE_SIZE, true) {
            Some(alias) => alias,
            None => {
                drop(state);
                UserSliceRaw::new(ptr as *mut u8, PAGE_SIZE).ensure_write(vm)?;
                state = self.state.lock();
                vm.resident_buffer(ptr, PAGE_SIZE, true)?
            }
        };
        let DatagramData::Pages(front) = &state.datagrams.front()?.data else { return None; };
        let reuse_tail = tail != 0 && front.len == len
            && state.tail.matches(&front.body, vm, ptr + len - tail, tail);
        let end = if tail == 0 || reuse_tail { None } else {
            drop(state);
            let out = UserSliceRaw::new((ptr + len - tail) as *mut u8, tail).ensure_write(vm)?;
            state = self.state.lock();
            Some(out)
        };
        if state.first_source.is_some() || state.ring.used != 0 { return None; }
        let pending = &state.datagrams.front()?.data;
        if pending.len() != len { return None; }
        let DatagramData::Pages(packet) = pending else { return None; };
        debug_assert_eq!(packet.body.len(), middle + usize::from(tail != 0) * PAGE_SIZE);
        packet.body.receive_prefix(vm, ptr + PAGE_SIZE, middle)?;
        // Only complete pages strictly after head were replaced. The
        // caller's VM lock holds the validated translation throughout.
        let dst = unsafe { core::slice::from_raw_parts_mut(head as *mut u8, PAGE_SIZE) };
        crate::utils::copy_resident(dst, &packet.head);
        if let Some(end) = end {
            // Bytes outside the datagram are private to the sender.
            // Do not expose them or overwrite the receiver's suffix.
            packet.body.copy_to(middle, end.to_mut());
        }
        let consumed = state.datagrams.pop_front()?;
        state.bytes -= len;
        if let DatagramData::Pages(packet) = consumed.data {
            if state.shutdown == 0 {
                if !reuse_tail {
                    // Do not write-protect the recipient for a one-off
                    // payload. A second queued packet must share the body.
                    if Arc::strong_count(&packet.body) > 1 {
                        state.tail.remember(&packet.body, vm, ptr + len - tail, tail);
                    } else {
                        state.tail.clear();
                    }
                }
                if state.datagrams.is_empty() {
                    state.last_body.retain(packet.body);
                }
            }
            let index = state.free_count;
            if index < state.free_packets.len() {
                state.free_packets[index] = Some(packet.head);
                state.free_count += 1;
            }
        }
        Some(len)
    }

    // Only the fixed FIFO prefix is eligible. Popping a general
    // datagram could free a frame or buffer with interrupts masked.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(super) fn pop_resident(&self, dst: &mut [u8]) -> Option<(usize, u16)> {
        let mut state = self.state.lock();
        if state.shutdown != 0 { return None; }
        if let Some(source) = state.first_source {
            let len = state.first_len as usize;
            let n = len.min(dst.len());
            copy_segment(&mut dst[..n], &state.first_data.0[..n]);
            state.first_source = None;
            state.bytes -= len;
            return Some((n, source));
        }
        if state.ring.used == 0 { return None; }
        let (n, peer, len) = state.ring.pop(dst, dst.len())?;
        state.bytes -= len;
        Some((n, peer))
    }

    pub(super) fn try_receive(&self, dst: &mut [u8]) -> Option<(usize, IpEndpoint)> {
        self.pop(dst, None, dst.len())
    }

    // A concurrent receiver may change the head during user address checks.
    // Do not truncate a different packet to the previous packet's length.
    pub(super) fn try_direct(&self, dst: &mut [u8], cap: usize) -> Option<(usize, IpEndpoint)> {
        self.pop(dst, None, cap)
    }

    #[inline]
    fn pop(&self, dst: &mut [u8], reader: Option<&Waker>, cap: usize) -> Option<(usize, IpEndpoint)> {
        let mut state = self.state.lock();
        if let Some(source) = state.first_source {
            let len = state.first_len as usize;
            let n = len.min(cap);
            if n > dst.len() { return None; }
            copy_segment(&mut dst[..n], &state.first_data.0[..n]);
            state.first_source = None;
            state.bytes -= len;
            return Some((n, IpEndpoint::new(LOCAL_IPV4, source)));
        }
        if state.ring.used != 0 {
            let (n, source, len) = state.ring.pop(dst, cap)?;
            state.bytes -= len;
            return Some((n, IpEndpoint::new(LOCAL_IPV4, source)));
        }
        let Some(front) = state.datagrams.front() else {
            if let Some(waker) = reader {
                state.register_reader(waker);
            }
            return None;
        };
        if front.data.len().min(cap) > dst.len() {
            return None;
        }
        let datagram = state.datagrams.pop_front().unwrap();
        state.bytes -= datagram.data.len();
        drop(state);
        let n = dst.len().min(cap);
        self.finish_pop(datagram, &mut dst[..n])
    }

    #[inline(never)]
    fn finish_pop(&self, mut datagram: Datagram, dst: &mut [u8]) -> Option<(usize, IpEndpoint)> {
        let size = datagram.data.copy_to(dst);
        if let DatagramData::Heap(data) = datagram.data {
            if data.capacity() > RECYCLE_SIZE && data.capacity() <= BULK_SIZE {
                let mut state = self.state.lock();
                if state.bulk.len() < BULK_COUNT {
                    state.bulk.push(data);
                }
            }
        }
        Some((size, datagram.source))
    }

    #[inline]
    fn enqueue(&self, source: IpEndpoint, data: &[u8]) -> usize {
        let (queued, reader) = {
            let mut state = self.state.lock();
            if state.full(data.len()) {
                return RX_BYTES;
            }
            #[cfg(not(feature = "smp"))]
            {
                state.last_body.clear();
                state.tail.clear();
            }
            // The in-place header, reusable ring and general FIFO are
            // ordered prefixes. Once the tail is in the general FIFO,
            // every new packet must follow it until it drains.
            if data.len() <= INLINE_DGRAM_CAP && state.first_source.is_none()
                && state.ring.used == 0 && state.datagrams.is_empty()
            {
                copy_segment(&mut state.first_data.0[..data.len()], data);
                state.first_source = Some(source.port);
                state.first_len = data.len() as u8;
            } else if data.len() > INLINE_DGRAM_CAP && data.len() <= RECYCLE_SIZE
                && state.ring.used < RECYCLE_COUNT && state.datagrams.is_empty()
            {
                state.ring.push(source, data);
            } else {
                state.enqueue_general(source, data);
            }
            state.bytes += data.len();
            (state.bytes, state.reader.take())
        };
        if let Some(reader) = reader {
            reader.wake();
        }
        queued
    }

    pub(super) fn receive(&self, dst: &mut [u8], reader: &Waker) -> Option<(usize, IpEndpoint)> {
        self.pop(dst, Some(reader), dst.len())
    }

    pub(super) fn readable(&self, reader: &Waker) -> bool {
        let mut state = self.state.lock();
        if state.shutdown & RCV_SHUTDOWN == 0 && state.first_source.is_none() && state.ring.used == 0 && state.datagrams.is_empty() {
            state.register_reader(reader);
            false
        } else {
            true
        }
    }

    pub(super) fn watch_hangup(&self, waker: &Waker) -> bool {
        let mut state = self.state.lock();
        if state.shutdown == SHUTDOWN_MASK { return true; }
        state.hangup.register(waker);
        false
    }

    // A blocked NIC writer must also observe a local SHUT_WR.
    pub(super) fn watch_writer(&self, waker: &Waker) -> bool {
        let mut state = self.state.lock();
        if state.shutdown & SEND_SHUTDOWN != 0 { return false; }
        state.writer.register(waker);
        true
    }

    pub(super) fn shutdown(&self, mask: u8) {
        let mut state = self.state.lock();
        state.shutdown |= mask;
        #[cfg(not(feature = "smp"))]
        {
            state.last_body.clear();
            state.tail.clear();
        }
        let mut wake = [None, None, None];
        if mask & RCV_SHUTDOWN != 0 { wake[0] = state.reader.take(); }
        if mask & SEND_SHUTDOWN != 0 { wake[1] = state.writer.take(); }
        if state.shutdown == SHUTDOWN_MASK { wake[2] = state.hangup.take(); }
        drop(state);
        for waiters in wake.into_iter().flatten() { waiters.wake(); }
    }

    pub(super) fn close(&self) {
        self.shutdown(SHUTDOWN_MASK);
        {
            let mut state = self.state.lock();
            state.first_source = None;
            state.datagrams.clear();
            state.ring = PacketRing::default();
            state.bulk.clear();
            #[cfg(not(feature = "smp"))]
            {
                state.free_packets = core::array::from_fn(|_| None);
                state.free_count = 0;
            }
            state.bytes = 0;
        }
    }
}
