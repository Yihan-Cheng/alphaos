// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::ops::Range;

pub trait MmioMapperHal {
    fn map_mmio_area(&self, range: Range<usize>) -> Range<usize>;
}
