// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: virtio-drivers 0.9.0 (see Cargo.lock and THIRD_PARTY.md).
//! necessary device implementation for ext4 filesystem

use lwext4_rust::KernelDevOp;
use alloc::sync::Arc;

use virtio_drivers::device::blk::VirtIOBlk;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::transport::{DeviceType, Transport};

use log::*;

use crate::{devices::BlockDevice, fs::devfs::loop_dev::LoopMount};

const BLOCK_SIZE: usize = 512;

enum DiskSource {
    Block(Arc<dyn BlockDevice>),
    Loop(LoopMount),
}

/// A disk device with a cursor.
pub struct Disk {
    block_id: usize,
    offset: usize,
    source: DiskSource,
}

impl Disk {
    /// Create a new disk.
    pub fn new(dev: Arc<dyn BlockDevice>) -> Self {
        Self {
            block_id: 0,
            offset: 0,
            source: DiskSource::Block(dev),
        }
    }

    pub fn from_loop(device: LoopMount) -> Self {
        Self { block_id: 0, offset: 0, source: DiskSource::Loop(device) }
    }

    /// Get the size of the disk.
    /// capacity() 以512 byte为单位
    pub fn size(&self) -> u64 {
        match &self.source {
            DiskSource::Block(dev) => dev.size(),
            DiskSource::Loop(device) => device.size as u64,
        }
    }

    pub fn flush(&self) -> Result<(), crate::syscall::SysError> {
        match &self.source {
            DiskSource::Block(device) => device.flush(),
            DiskSource::Loop(device) => device.flush(),
        }
    }

    /// Get the position of the cursor.
    pub fn position(&self) -> u64 {
        (self.block_id * BLOCK_SIZE + self.offset) as u64
    }

    /// Set the position of the cursor.
    pub fn set_position(&mut self, pos: u64) {
        self.block_id = pos as usize / BLOCK_SIZE;
        self.offset = pos as usize % BLOCK_SIZE;
    }

    /// Read within one or more blocks, returns the number of bytes read.
    pub fn read_one(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
        let dev = match &self.source {
            DiskSource::Block(dev) => dev,
            DiskSource::Loop(device) => {
                let count = device.read(self.position() as usize, buf)?;
                self.set_position(self.position() + count as u64);
                return Ok(count);
            }
        };
        let read_size = if self.offset == 0 && buf.len() >= BLOCK_SIZE {
            // batch whole blocks (up to 64 blocks = 32KB per VirtIO request)
            let max_blocks = 64;
            let blocks = (buf.len() / BLOCK_SIZE).min(max_blocks);
            let bytes = blocks * BLOCK_SIZE;
            dev.read_block(self.block_id, &mut buf[0..bytes]);
            self.block_id += blocks;
            bytes
        } else {
            // partial block
            let mut data = [0u8; BLOCK_SIZE];
            let start = self.offset;
            let count = buf.len().min(BLOCK_SIZE - self.offset);

            dev.read_block(self.block_id, &mut data);
            buf[..count].copy_from_slice(&data[start..start + count]);

            self.offset += count;
            if self.offset >= BLOCK_SIZE {
                self.block_id += 1;
                self.offset -= BLOCK_SIZE;
            }
            count
        };
        Ok(read_size)
    }

    /// Write within one or more blocks, returns the number of bytes written.
    pub fn write_one(&mut self, buf: &[u8]) -> Result<usize, i32> {
        let dev = match &self.source {
            DiskSource::Block(dev) => dev,
            DiskSource::Loop(device) => {
                let count = device.write(self.position() as usize, buf)?;
                self.set_position(self.position() + count as u64);
                return Ok(count);
            }
        };
        let write_size = if self.offset == 0 && buf.len() >= BLOCK_SIZE {
            // batch whole blocks (up to 64 blocks = 32KB per VirtIO request)
            let max_blocks = 64;
            let blocks = (buf.len() / BLOCK_SIZE).min(max_blocks);
            let bytes = blocks * BLOCK_SIZE;
            dev.write_block(self.block_id, &buf[0..bytes]);
            self.block_id += blocks;
            bytes
        } else {
            // partial block
            let mut data = [0u8; BLOCK_SIZE];
            let start = self.offset;
            let count = buf.len().min(BLOCK_SIZE - self.offset);

            dev.read_block(self.block_id, &mut data);
            data[start..start + count].copy_from_slice(&buf[..count]);
            dev.write_block(self.block_id, &data);

            self.offset += count;
            if self.offset >= BLOCK_SIZE {
                self.block_id += 1;
                self.offset -= BLOCK_SIZE;
            }
            count
        };
        Ok(write_size)
    }
}

impl KernelDevOp for Disk {
    //type DevType = Box<Disk>;
    type DevType = Disk;

    fn read(dev: &mut Self, mut buf: &mut [u8]) -> Result<usize, i32> {
        debug!("READ block device buf={}", buf.len());
        let mut read_len = 0;
        while !buf.is_empty() {
            match dev.read_one(buf) {
                Ok(0) => break,
                Ok(n) => {
                    let tmp = buf;
                    buf = &mut tmp[n..];
                    read_len += n;
                }
                Err(_e) => return Err(-1),
            }
        }
        debug!("READ rt len={}", read_len);
        Ok(read_len)
    }
    fn write(dev: &mut Self, mut buf: &[u8]) -> Result<usize, i32> {
        debug!("WRITE block device buf={}", buf.len());
        let mut write_len = 0;
        while !buf.is_empty() {
            match dev.write_one(buf) {
                Ok(0) => break,
                Ok(n) => {
                    buf = &buf[n..];
                    write_len += n;
                }
                Err(_e) => return Err(-1),
            }
        }
        debug!("WRITE rt len={}", write_len);
        Ok(write_len)
    }
    fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {
        Ok(0)
    }
    fn seek(dev: &mut Self, off: i64, whence: i32) -> Result<i64, i32> {
        let size = dev.size();
        debug!(
            "SEEK block device size:{}, pos:{}, offset={}, whence={}",
            size,
            &dev.position(),
            off,
            whence
        );
        let new_pos = match whence as u32 {
            lwext4_rust::bindings::SEEK_SET => Some(off),
            lwext4_rust::bindings::SEEK_CUR => {
                dev.position().checked_add_signed(off).map(|v| v as i64)
            }
            lwext4_rust::bindings::SEEK_END => size.checked_add_signed(off).map(|v| v as i64),
            _ => {
                error!("invalid seek() whence: {}", whence);
                Some(off)
            }
        }
        .ok_or(-1)?;

        if new_pos as u64 > size {
            warn!("Seek beyond the end of the block device");
        }
        dev.set_position(new_pos as u64);
        Ok(new_pos)
    }
}