// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! char device: serial
//! adapt from Phoenix
#![allow(dead_code)]
pub mod uart;

use core::task::Waker;

use alloc::{boxed::Box, collections::vec_deque::VecDeque, string::ToString, sync::Arc, vec::Vec};
use async_trait::async_trait;
use hal::constant::{Constant, ConstantsHal};
use lazy_static::lazy_static;
use uart::{Uart, UART_BAUD_RATE, UART_BUF_LEN};
use alloc::vec;

use crate::{devices::{CharDevice, DevId, Device, DeviceMajor, DeviceMeta, DeviceType, DEVICE_MANAGER}, sync::{mutex::SpinNoIrqLock, UPSafeCell}, utils::{get_waker, suspend_now, RingBuffer}, with_methods};

lazy_static! {
    /// WARNING: should only be called after devices manager finish init
    pub static ref UART0: Arc<dyn CharDevice> = {
        let serial = DEVICE_MANAGER.lock()
        .find_dev_by_major(DeviceMajor::Serial)
        .into_iter()
        .map(|device| device.as_char().unwrap())
        .next()
        .unwrap();
        serial.clone()
    };
}

pub trait UartDriver: Send + Sync {
    fn init(&mut self);
    fn putc(&mut self, byte: u8);
    fn getc(&mut self) -> u8;
    fn poll_in(&self) -> bool;
    fn poll_out(&self) -> bool;
}

pub struct Serial {
    meta: DeviceMeta,
    uart: SpinNoIrqLock<Box<dyn UartDriver>>,
    inner: SpinNoIrqLock<SerialInner>,
}

pub struct SerialInner {
    read_buf: RingBuffer,
    /// Hold wakers of pollin tasks.
    pollin_queue: VecDeque<Waker>,
}

unsafe impl Send for Serial {}
unsafe impl Sync for Serial {}

impl Serial {
    pub fn new(mmio_base: usize, mmio_size: usize, irq_no: usize, driver: Box<dyn UartDriver>) -> Self {
        let meta = DeviceMeta {
            dev_id: DevId {
                major: DeviceMajor::Serial,
                minor: 0,
            },
            name: "serial".to_string(),
            need_mapping: true,
            mmio_ranges: vec![mmio_base..mmio_base+mmio_size],
            irq_no: Some(irq_no),
            dtype: DeviceType::Char,
        };

        Self {
            meta,
            uart: SpinNoIrqLock::new(driver),
            inner: SpinNoIrqLock::new(SerialInner {
                read_buf: RingBuffer::new(UART_BUF_LEN),
                pollin_queue: VecDeque::new(),
            }),
        }
    }

    with_methods!(inner: SerialInner);
}

#[async_trait]
impl CharDevice for Serial {
    async fn read(&self, buf: &mut [u8]) -> usize {
        // log::info!("CharDevice read");
        while !self.poll_in().await {
            suspend_now().await
        }
        // The queued bytes and the hardware FIFO form one ordered input stream.
        // Hold inner -> uart in both read and IRQ paths so another hart cannot
        // enqueue an older byte while read() returns a newer hardware byte.
        self.with_mut_inner(|inner| {
            let mut len = inner.read_buf.read(buf);
            let mut uart = self.uart.lock();
            while len < buf.len() && uart.poll_in() {
                buf[len] = uart.getc();
                len += 1;
            }
            // Drain any remaining hardware FIFO bytes into the software ring buffer
            // so edge-triggered IRQ lines (e.g. LoongArch LS7A) always de-assert cleanly.
            while !inner.read_buf.is_full() && uart.poll_in() {
                let byte = uart.getc();
                inner.read_buf.enqueue(byte);
            }
            len
        })
    }

    async fn write(&self, buf: &[u8]) -> usize {
        hal::console::with_stdout_lock(|| {
            let mut uart = self.uart.lock();
            for &c in buf { uart.putc(c); }
        });
        buf.len()
    }

    async fn poll_in(&self) -> bool {
        let waker = get_waker().await;
        self.with_mut_inner(|inner| {
            let uart = self.uart.lock();
            if uart.poll_in() || !inner.read_buf.is_empty() { return true; }
            inner.pollin_queue.push_back(waker);
            false
        })
    }

    // TODO:

    async fn poll_out(&self) -> bool {
        true
    }
}

impl Device for Serial {
    fn meta(&self) -> &DeviceMeta {
        &self.meta
    }

    fn init(&self) {
        self.uart.lock().init();
    }

    fn handle_irq(&self) {
        let waiting = self.with_mut_inner(|inner| {
            let mut uart = self.uart.lock();
            while !inner.read_buf.is_full() && uart.poll_in() {
                let byte = uart.getc();
                inner.read_buf.enqueue(byte);
            }
            inner.pollin_queue.pop_front()
        });
        if let Some(waker) = waiting { waker.wake(); }
    }

    fn as_char(self: Arc<Self>) -> Option<Arc<dyn CharDevice>> {
        Some(self)
    }
}
