// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! Synchronization and interior mutability primitives
pub mod up;

pub use up::UPSafeCell;

extern crate alloc;
/// safe cell type for uniprocessor systems
pub mod mutex;

pub mod lazy;
