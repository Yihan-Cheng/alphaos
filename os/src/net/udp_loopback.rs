//! IPv4 loopback UDP delivery. A connected endpoint wins over a wildcard listener.

use alloc::{
    boxed::Box,
    collections::{btree_map::BTreeMap, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::task::Waker;
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};

use crate::{sync::mutex::SpinLock, syscall::SysError};

use super::{addr::LOCAL_IPV4, raw};

const RX_BYTES: usize = 256 * 1024;
const RX_DATAGRAMS: usize = 256;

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

enum DatagramData {
    Inline { len: u8, buf: [u8; INLINE_DGRAM_CAP] },
    Heap(Box<[u8]>),
}

impl DatagramData {
    #[inline]
    fn from_slice(src: &[u8]) -> Self {
        if src.len() <= INLINE_DGRAM_CAP {
            let mut buf = [0u8; INLINE_DGRAM_CAP];
            buf[..src.len()].copy_from_slice(src);
            Self::Inline { len: src.len() as u8, buf }
        } else {
            Self::Heap(src.into())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { len, buf } => &buf[..*len as usize],
            Self::Heap(b) => b,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len as usize,
            Self::Heap(b) => b.len(),
        }
    }
}

pub(crate) struct Datagram {
    source: IpEndpoint,
    data: DatagramData,
}

impl Datagram {
    pub(super) fn new(source: IpEndpoint, data: &[u8]) -> Self {
        Self { source, data: DatagramData::from_slice(data) }
    }

    pub(crate) fn parts(&self) -> (IpEndpoint, &[u8]) {
        (self.source, self.data.as_slice())
    }
}

#[derive(Default)]
struct InboxState {
    datagrams: VecDeque<Datagram>,
    bytes: usize,
    reader: Option<Waker>,
}

pub(super) struct Inbox {
    state: SpinLock<InboxState>,
}

static PORTS: SpinLock<BTreeMap<u16, Vec<Binding>>> = SpinLock::new(BTreeMap::new());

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
    }
}

pub(super) enum Delivery {
    Stack,
    // Matching by port alone would deliver to the wrong connected peer.
    Filtered,
    Queued { backlog: bool },
}

pub(super) fn deliver(
    local: IpListenEndpoint, destination: IpEndpoint, data: &[u8],
) -> Result<Delivery, SysError> {
    if destination.addr != LOCAL_IPV4
        || local.addr.is_some_and(|addr| addr != LOCAL_IPV4)
        || raw::observes_udp()
    {
        return Ok(Delivery::Stack);
    }
    let source = IpEndpoint::new(LOCAL_IPV4, local.port);
    let queue = {
        let ports = PORTS.lock();
        let Some(bindings) = ports.get(&destination.port) else {
            return Ok(Delivery::Stack);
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
    match queue {
        Some(queue) => queue.enqueue(source, data),
        // smoltcp has only the local binding, not our connected-peer filter.
        None => Ok(Delivery::Filtered),
    }
}

impl Inbox {
    pub(super) fn new() -> Self {
        Self {
            state: SpinLock::new(InboxState::default()),
        }
    }

    #[inline]
    pub(super) fn take(&self, reader: &Waker) -> Option<Datagram> {
        let mut state = self.state.lock();
        let Some(datagram) = state.datagrams.pop_front() else {
            if !state.reader.as_ref().is_some_and(|w| w.will_wake(reader)) {
                state.reader = Some(reader.clone());
            }
            return None;
        };
        state.bytes -= datagram.data.len();
        Some(datagram)
    }

    fn enqueue(&self, source: IpEndpoint, data: &[u8]) -> Result<Delivery, SysError> {
        let (reader, backlog) = {
            let mut state = self.state.lock();
            if state.datagrams.len() == RX_DATAGRAMS || data.len() > RX_BYTES - state.bytes {
                return Err(SysError::ENOBUFS);
            }
            let backlog = !state.datagrams.is_empty();
            state.datagrams.push_back(Datagram {
                source,
                data: DatagramData::from_slice(data),
            });
            state.bytes += data.len();
            (state.reader.take(), backlog)
        };
        if let Some(reader) = reader {
            reader.wake();
        }
        Ok(Delivery::Queued { backlog })
    }

    pub(super) fn readable(&self, reader: &Waker) -> bool {
        let mut state = self.state.lock();
        if state.datagrams.is_empty() {
            if !state.reader.as_ref().is_some_and(|old| old.will_wake(reader)) {
                state.reader = Some(reader.clone());
            }
            false
        } else {
            true
        }
    }

    pub(super) fn close(&self) {
        let reader = {
            let mut state = self.state.lock();
            state.datagrams.clear();
            state.bytes = 0;
            state.reader.take()
        };
        if let Some(reader) = reader {
            reader.wake();
        }
    }
}
