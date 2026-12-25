//! IPv4 loopback UDP delivery. A connected endpoint wins over a wildcard listener.

use alloc::{
    collections::{btree_map::BTreeMap, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::Waker;
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};

use crate::{sync::mutex::SpinLock, syscall::SysError};

use super::{addr::LOCAL_IPV4, raw};

#[cfg(not(feature = "smp"))]
use {
    alloc::boxed::Box,
    crate::{config::PAGE_SIZE, mm::{UserSliceRaw, UserVmSpace}, utils::page_stream::PageStream},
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

// A datagram is one queue entry, even when the receiver truncates
// it. Keep the frequently modified header and trailing partial page
// independent from the protected full pages in the middle.
#[cfg(not(feature = "smp"))]
struct PagePacket {
    edges: Vec<u8>,
    body: PageStream,
}

#[cfg(not(feature = "smp"))]
impl PagePacket {
    fn snapshot(vm: &mut UserVmSpace, ptr: usize, len: usize,
        spare: Option<Box<Self>>) -> Option<Box<Self>> {
        let tail = len % PAGE_SIZE;
        let middle = len - PAGE_SIZE - tail;
        let mut packet = match spare {
            Some(packet) => packet,
            None => Box::try_new(Self {
                edges: Vec::new(),
                body: PageStream::new(BULK_SIZE, 0),
            }).ok()?,
        };
        debug_assert!(packet.body.is_empty());
        let need = PAGE_SIZE + tail;
        if need > packet.edges.len() {
            packet.edges.try_reserve_exact(need - packet.edges.len()).ok()?;
        }
        packet.edges.resize(need, 0);
        {
            let head = UserSliceRaw::new(ptr as *const u8, PAGE_SIZE).ensure_read(vm)?;
            crate::utils::fast_copy(&mut packet.edges[..PAGE_SIZE], head.to_ref());
        }
        if tail != 0 {
            let end = UserSliceRaw::new((ptr + len - tail) as *const u8, tail).ensure_read(vm)?;
            crate::utils::fast_copy(&mut packet.edges[PAGE_SIZE..], end.to_ref());
        }
        // No borrowed userspace slice survives the PTE updates. The
        // whole middle fits in one transfer (UDP payload <= 65507).
        packet.body.transfer(vm, ptr + PAGE_SIZE, middle, true)?;
        Some(packet)
    }

    fn copy_to(&mut self, dst: &mut [u8]) -> usize {
        let len = dst.len().min(self.edges.len() + self.body.len());
        let first = len.min(PAGE_SIZE);
        let n = self.body.len().min(len - first);
        crate::utils::fast_copy(&mut dst[..first], &self.edges[..first]);
        if n != 0 {
            self.body.read(&mut dst[first..first + n]);
        }
        if first + n < len {
            crate::utils::fast_copy(&mut dst[first + n..len], &self.edges[PAGE_SIZE..len - n]);
        }
        len
    }
}

enum DatagramData {
    Inline { len: u8, buf: InlineBytes },
    Heap(Vec<u8>),
    #[cfg(not(feature = "smp"))]
    Pages(Box<PagePacket>),
}

impl DatagramData {
    #[inline]
    fn from_slice(src: &[u8], spare: &mut Vec<Vec<u8>>) -> Self {
        if src.len() <= INLINE_DGRAM_CAP {
            let mut buf = InlineBytes([0; INLINE_DGRAM_CAP]);
            crate::utils::fast_copy(&mut buf.0[..src.len()], src);
            Self::Inline { len: src.len() as u8, buf }
        } else {
            let mut v = if src.len() <= BULK_SIZE {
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
            Self::Pages(packet) => packet.edges.len() + packet.body.len(),
        }
    }
}

struct Datagram {
    source: IpEndpoint,
    data: DatagramData,
}

#[derive(Default)]
struct InboxState {
    datagrams: VecDeque<Datagram>,
    spare: Vec<Vec<u8>>,
    bulk: Vec<Vec<u8>>,
    // Never retain a reference to a sender frame after consumption.
    // Up to one burst of empty packet shells, bounded independently
    // of retained full-datagram buffers. No live frames in the pool.
    #[cfg(not(feature = "smp"))]
    free_packets: [Option<Box<PagePacket>>; 8],
    bytes: usize,
    reader: Option<Waker>,
}

pub(super) struct Inbox {
    state: SpinLock<InboxState>,
}

static PORTS: SpinLock<BTreeMap<u16, Vec<Binding>>> = SpinLock::new(BTreeMap::new());
static PORTS_GEN: AtomicU64 = AtomicU64::new(1);

pub(super) struct PeerCache {
    gen: u64,
    dst: IpEndpoint,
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
        .filter(|entry| entry.gen == gen && entry.dst == destination)?.inbox.upgrade()?;
    let spare = {
        let mut state = queue.state.lock();
        if state.datagrams.len() == RX_DATAGRAMS || len > RX_BYTES - state.bytes {
            return None;
        }
        state.datagrams.try_reserve(1).ok()?;
        state.free_packets.iter_mut().find_map(Option::take)
    };
    let packet = PagePacket::snapshot(vm, ptr, len, spare)?;
    let mut state = queue.state.lock();
    // No other syscall runs on this single core between reservation
    // and publication. Recheck both limits for the ordinary drop case.
    if state.datagrams.len() == RX_DATAGRAMS || len > RX_BYTES - state.bytes {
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
            if entry.gen == gen && entry.dst == destination {
                if let Some(queue) = entry.inbox.upgrade() {
                    drop(guard);
                    return Some(queue.enqueue(source, data));
                }
            }
        }
    }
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
            dst: destination,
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
        self.state.lock().datagrams.front().map(|packet| packet.data.len())
    }

    #[cfg(not(feature = "smp"))]
    pub(super) fn receive_pages(&self, vm: &mut UserVmSpace, ptr: usize, cap: usize) -> Option<usize> {
        let len = {
            let state = self.state.lock();
            let pending = &state.datagrams.front()?.data;
            if !matches!(pending, DatagramData::Pages(_)) || pending.len() > cap {
                return None;
            }
            pending.len()
        };
        // Validate the edges without holding the queue across page
        // faults. A failed preflight never consumes the datagram.
        let tail = len % PAGE_SIZE;
        let middle = len - PAGE_SIZE - tail;
        let head = UserSliceRaw::new(ptr as *mut u8, PAGE_SIZE).ensure_write(vm)?;
        let end = if tail == 0 { None } else {
            Some(UserSliceRaw::new((ptr + len - tail) as *mut u8, tail).ensure_write(vm)?)
        };
        let mut state = self.state.lock();
        let pending = &mut state.datagrams.front_mut()?.data;
        if pending.len() != len { return None; }
        let DatagramData::Pages(packet) = pending else { return None; };
        packet.body.transfer(vm, ptr + PAGE_SIZE, middle, false)?;
        crate::utils::fast_copy(head.to_mut(), &packet.edges[..PAGE_SIZE]);
        if let Some(end) = end {
            crate::utils::fast_copy(end.to_mut(), &packet.edges[PAGE_SIZE..]);
        }
        let consumed = state.datagrams.pop_front()?;
        state.bytes -= len;
        if let DatagramData::Pages(packet) = consumed.data {
            debug_assert!(packet.body.is_empty());
            if let Some(slot) = state.free_packets.iter_mut().find(|s| s.is_none()) {
                *slot = Some(packet);
            }
        }
        Some(len)
    }

    pub(super) fn try_receive(&self, dst: &mut [u8]) -> Option<(usize, IpEndpoint)> {
        self.pop(dst, None, dst.len())
    }

    // A concurrent receiver may change the head during user address checks.
    // Do not truncate a different packet to the previous packet's length.
    pub(super) fn try_direct(&self, dst: &mut [u8], cap: usize) -> Option<(usize, IpEndpoint)> {
        self.pop(dst, None, cap)
    }

    fn pop(&self, dst: &mut [u8], reader: Option<&Waker>, cap: usize) -> Option<(usize, IpEndpoint)> {
        let mut datagram = {
            let mut state = self.state.lock();
            let Some(front) = state.datagrams.front() else {
                if let Some(waker) = reader {
                    state.reader = Some(waker.clone());
                }
                return None;
            };
            if front.data.len().min(cap) > dst.len() {
                return None;
            }
            let datagram = state.datagrams.pop_front().unwrap();
            state.bytes -= datagram.data.len();
            datagram
        };
        let size = datagram.data.copy_to(dst);
        if let DatagramData::Heap(data) = datagram.data {
            if data.capacity() <= RECYCLE_SIZE {
                let mut state = self.state.lock();
                if state.spare.len() < RECYCLE_COUNT {
                    state.spare.push(data);
                }
            } else if data.capacity() <= BULK_SIZE {
                let mut state = self.state.lock();
                if state.bulk.len() < BULK_COUNT {
                    state.bulk.push(data);
                }
            }
        }
        Some((size, datagram.source))
    }

    fn enqueue(&self, source: IpEndpoint, data: &[u8]) -> usize {
        let (queued, reader) = {
            let mut state = self.state.lock();
            if state.datagrams.len() == RX_DATAGRAMS || data.len() > RX_BYTES - state.bytes {
                return RX_BYTES;
            }
            let spare = if data.len() <= RECYCLE_SIZE { &mut state.spare } else { &mut state.bulk };
            let payload = DatagramData::from_slice(data, spare);
            state.datagrams.push_back(Datagram { source, data: payload });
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
        if state.datagrams.is_empty() {
            state.reader = Some(reader.clone());
            false
        } else {
            true
        }
    }

    pub(super) fn close(&self) {
        let reader = {
            let mut state = self.state.lock();
            state.datagrams.clear();
            state.spare.clear();
            state.bulk.clear();
            #[cfg(not(feature = "smp"))]
            { state.free_packets = core::array::from_fn(|_| None); }
            state.bytes = 0;
            state.reader.take()
        };
        if let Some(reader) = reader {
            reader.wake();
        }
    }
}
