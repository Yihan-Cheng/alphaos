//! S4-01 interface specification only: no backend, VM, locks or runtime implementation.
//! Deliberately outside Cargo workspace. Compile checks are not G-B1/2/3 evidence.
#![no_std]
#![allow(async_fn_in_trait)]
use core::{future::Future, task::{Context, Poll}};

macro_rules! id {
    ($($n:ident),*) => {$(#[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct $n(pub u64);)*};
}
id!(MountId, Incarnation, PublishId, VmId, VmaEpoch, MappingId, PageId,
    ModGen, OpId, TicketId, ErrorSeq, RangeEpoch, WaitId);
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileKey { pub mount: u64, pub inode: u64, pub incarnation: u64 }
#[repr(C)]
pub struct SessionToken { slot: u64, epoch: u64 } // No Copy/Clone: C pin has one owner.
#[derive(Clone, Copy, Debug)]
pub struct FileRange { pub start: u64, pub end: u64 } // validated half-open, checked arithmetic
#[derive(Clone, Copy, Debug)]
pub struct MappingKey { pub vm: VmId, pub vma: VmaEpoch, pub id: MappingId }
#[derive(Clone, Copy, Debug)]
pub struct Observer { pub seen: ErrorSeq }
#[derive(Clone, Copy, Debug)]
pub enum Error { NoMemory, TooManyFiles, Overflow, Io, Stale, Cancelled, Invalid, Access, BeyondEof }
pub enum Attempt<T, W> { Ready(T), Retry(W), Error(Error) }
pub enum Access { Read, Write }
pub enum SyncKind { File, Data, Mapped }
pub enum RegistryPhase { Initializing(PublishId), Live(PublishId), Retiring(PublishId) }
pub enum MappingPhase { Installing, Attached, Revoking, Detached }
pub enum BackendPhase { Linked, UnlinkedPinned, Reclaiming, ReclaimFailed, Reclaimed }
pub struct PageState<O> {
    pub id: PageId, pub mod_gen: ModGen, pub written_gen: ModGen,
    pub pending: bool, pub inflight: Option<O>,
    pub writers: u32, pub grants: u32, pub snapshot_closed: bool,
}
/// O must retain entry operation + immutable completion result, not merely its numeric ID.
pub struct Target<P, O> { pub page: P, pub gen: ModGen, pub entry_op: Option<O>, pub bytes: FileRange }
/// Implementations own strong condition/object references and a pre-reserved wait slot.
/// Poll: check/register/recheck under same event lock; wake outside it; Drop unregisters by ID.
pub trait WaitToken: Future<Output = Result<(), Error>> { fn id(&self) -> WaitId; }
/// Reference operations on retained handles cannot allocate; no implicit async work in Drop.
pub trait Retained { fn key(&self) -> FileKey; }
pub trait RangeLease { fn epoch(&self) -> RangeEpoch; fn range(&self) -> FileRange; }
/// Exclusive, drained range-change capability; ordinary shared leases cannot resize.
pub trait ChangeLease: RangeLease {}
pub trait SyncTicket {
    fn id(&self) -> TicketId;
    fn observer_start(&self) -> ErrorSeq;
    // Cancelling this future drops observation only; submitted ops already have runtime ownership.
    async fn finish(self) -> Result<ErrorSeq, Error>;
}
pub trait BackendSession: Retained {
    type ReleaseReceipt;
    async fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize, Error>;
    async fn write_at(&self, offset: u64, src: &[u8]) -> Result<usize, Error>;
    async fn resize(&self, new_len: u64, change: &impl ChangeLease) -> Result<(), Error>;
    async fn flush(&self) -> Result<(), Error>;
    // Receipt is preallocated. Release transfers responsibility even on reclamation failure.
    fn release(self) -> Self::ReleaseReceipt;
}
pub trait FileRegistry {
    type Session: BackendSession;
    type File: FileState;
    async fn resolve_or_create(&self, pinned: Self::Session) -> Result<Self::File, Error>;
}
pub trait FileState: Retained {
    type Page: Retained;
    type Lease: RangeLease;
    type Ticket: SyncTicket;
    type Wait: WaitToken;
    async fn acquire_range(&self, range: FileRange) -> Result<Self::Lease, Error>;
    async fn get_or_load_page(&self, offset: u64, lease: &Self::Lease) -> Result<Self::Page, Error>;
    async fn begin_sync(&self, range: FileRange, kind: SyncKind, observer: Observer) -> Result<Self::Ticket, Error>;
    async fn change_length(&self, new_len: u64) -> Result<(), Error>;
}
/// Only synchronous closures see user bytes. No user slice/lease is returned across await.
/// Adapters must reject/revalidate changed VMA/EOF/page on every retry and chunk.
pub trait UserAccess {
    async fn copy_in(&self, addr: usize, kernel_dst: &mut [u8]) -> Result<usize, Error>;
    async fn copy_out(&self, addr: usize, kernel_src: &[u8]) -> Result<usize, Error>;
}
pub trait VmAccess {
    type Lease; // non-Clone, short copy only; pin + VMA validity + writer accounting
    type Wait: WaitToken;
    type Prepared; // allocated/reserved outside VM lock; retained page/range/root credits
    fn try_resolve(&mut self, addr: usize, len: usize, access: Access,
                   prepared: &Self::Prepared) -> Attempt<Self::Lease, Self::Wait>;
}
pub trait MappingHal {
    type Protected; // generated only after PTE update + required local TLB completion
    type Notice; // private constructor: page generation notice + grant reservation
    fn arm_next_write(&mut self, mapping: MappingKey) -> Result<Self::Protected, Error>;
    fn grant_after_notice(&mut self, mapping: MappingKey, notice: Self::Notice) -> Result<(), Error>;
}
pub trait PageProtocol {
    type Wait: WaitToken;
    type WriteLease;
    type Prepared;
    type Snapshot;
    type Op;
    fn try_write(&self, prepared: &Self::Prepared) -> Attempt<Self::WriteLease, Self::Wait>;
    async fn prepare_writeback(&self, prepared: Self::Prepared) -> Result<Self::Snapshot, Error>;
    // Atomic ownership transfer to pre-reserved completion slot; no allocation at commit.
    fn submit(&self, snapshot: Self::Snapshot) -> Result<Self::Op, (Error, Self::Snapshot)>;
    fn poll_complete(&self, op: &Self::Op, cx: &mut Context<'_>) -> Poll<Result<(), Error>>;
}
const _: () = assert!(core::mem::size_of::<FileKey>() == 24);
const _: () = assert!(core::mem::size_of::<SessionToken>() == 16);
