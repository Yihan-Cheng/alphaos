// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use alloc::{boxed::Box, collections::VecDeque, vec::Vec};
use core::any::Any;
use smoltcp::phy::{DeviceCapabilities, Medium};

use crate::devices::{net::EthernetAddress, DevError, DevResult, NetBufPtrTrait, NetDevice};

const MAX_RECYCLED_BUFFERS: usize = 32;

/// A loopback device that sends packets back to the same device.
pub struct LoopbackDevice {
    queue: VecDeque<Box<LoopbackBuf>>,
    recycled: Vec<Box<LoopbackBuf>>,
}

impl LoopbackDevice {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            queue: VecDeque::new(),
            recycled: Vec::new(),
        })
    }
}

struct LoopbackBuf(Vec<u8>);

fn into_loopback_buffer(buffer: Box<dyn NetBufPtrTrait>) -> DevResult<Box<LoopbackBuf>> {
    let buffer: Box<dyn Any> = buffer;
    buffer.downcast().map_err(|_| DevError::InvalidParam)
}

impl NetBufPtrTrait for LoopbackBuf {
    fn packet(&self) -> &[u8] {
        self.0.as_slice()
    }
    fn packet_mut (&mut self) -> &mut [u8] {
        &mut self.0
    }
    fn packet_len(&self) -> usize {
        self.0.len()
    }
}
impl NetDevice for LoopbackDevice {
    fn capabilities(&self) -> smoltcp::phy::DeviceCapabilities {
        let mut cp = DeviceCapabilities::default();
        cp.max_transmission_unit = 65535;
        cp.max_burst_size = None;
        cp.medium = Medium::Ip;
        cp.checksum = smoltcp::phy::ChecksumCapabilities::ignored();
        cp
    }

    fn receive(&mut self) ->  DevResult<Box<dyn NetBufPtrTrait>> {
        let buffer = self.queue.pop_front().ok_or(DevError::Again)?;
        Ok(buffer)
    }

    fn transmit(&mut self, tx_buf: Box<dyn NetBufPtrTrait>) -> DevResult {
        self.queue.push_back(into_loopback_buffer(tx_buf)?);
        Ok(())
    }

    fn alloc_tx_buffer(&mut self, size: usize) -> DevResult<Box<dyn NetBufPtrTrait>> {
        let mut buffer = self.recycled.pop().unwrap_or_else(|| Box::new(LoopbackBuf(Vec::new())));
        buffer.0.clear();
        buffer.0.resize(size, 0);
        Ok(buffer)
    }

    fn recycle_rx_buffer(&mut self, rx_buf: Box<dyn NetBufPtrTrait>) -> DevResult {
        if self.recycled.len() < MAX_RECYCLED_BUFFERS {
            self.recycled.push(into_loopback_buffer(rx_buf)?);
        }
        Ok(())
    }

    fn recycle_tx_buffer(&mut self) -> DevResult{
        Ok(())
    }

    fn mac_address(&self) -> crate::devices::net::EthernetAddress {
        EthernetAddress([0; 6])
    }

    fn can_transmit(&self) -> bool {
        true
    }
    fn can_receive(&self) -> bool {
        true
    }
    fn rx_queue_size(&self) -> usize {
        usize::MAX
    }
    fn tx_queue_size(&self) -> usize {
        usize::MAX
    }
}
