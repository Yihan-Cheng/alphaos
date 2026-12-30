// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! virtual file system dentry

use core::{default, mem::MaybeUninit, sync::atomic::{AtomicBool, AtomicU8, Ordering}};

use crate::{fs::{vfs::{dentry, inode::InodeMode}, OpenFlags}, sync::mutex::SpinLock, syscall::SysError, utils::rel_path_to_abs};

use super::{superblock, File, Inode, SuperBlock};

use alloc::{
    boxed::Box,
    collections::btree_map::BTreeMap, format, string::{String, ToString}, sync::{Arc, Weak}, vec::Vec
};
use log::{info, warn};
use hashbrown::HashMap;
use crate::fs::tmpfs::{dentry::TmpDentry, inode::TmpInode};


// ChildMap only accepts a single str. Hash the same bytes for borrowed
// lookups, owned keys, raw entries and resizes. Mix both ends of the hash:
// hashbrown uses the high bits for the tag and low bits for the bucket.
#[inline]
pub(crate) fn name_hash(bytes: &[u8]) -> u64 {
    let key = match bytes {
        [a] => 0x01000000 | u32::from(*a),
        [a, b] => u32::from_le_bytes([*a, *b, 0, 2]),
        [a, b, c] => u32::from_le_bytes([*a, *b, *c, 3]),
        [a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]),
        [a, b, c, d, rest @ ..] if rest.len() <= 4 => {
            let start = u32::from_le_bytes([*a, *b, *c, *d]);
            let end = u32::from_le_bytes(bytes[bytes.len()-4..].try_into().unwrap());
            let key = ((start as u64) << 32) | end as u64;
            let product = (key ^ bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            return product ^ product.rotate_right(29);
        }
        _ => {
            use core::hash::{BuildHasher, Hasher};
            let mut h = hashbrown::hash_map::DefaultHashBuilder::default().build_hasher();
            h.write(bytes);
            return h.finish();
        }
    };
    let product = u64::from(key).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    product ^ product.rotate_right(29)
}

#[derive(Default)]
pub(crate) struct NameHasher(u64);

impl core::hash::Hasher for NameHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) { self.0 = name_hash(bytes); }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        // The single str ends in a fixed 0xff.
        debug_assert_eq!(n, 0xff);
    }
    #[inline]
    fn finish(&self) -> u64 { self.0 }
}

/// Keep short names in the same space as a shared string. The directory
/// key and dentry each own their name even after unlink or relocation.
#[derive(Clone, Eq, PartialEq)]
pub struct EntryName(NameStorage);

#[derive(Clone, Eq, PartialEq)]
enum NameStorage {
    // Zero-padded bytes followed by their length. Keep the whole
    // payload in one word when moving a short key between owners.
    Inline([u8; 8]),
    Shared(Arc<str>),
}

const _: () = assert!(size_of::<EntryName>() == size_of::<Arc<str>>());

impl EntryName {
    /// A raw bucket match still requires exact byte equality. Compare
    /// short names in place without a call to a variable-length memcmp.
    #[inline]
    pub(crate) fn matches_name(&self, name: &str) -> bool {
        if let NameStorage::Inline(bytes) = &self.0 {
            if bytes[7] as usize != name.len() { return false; }
            match name.as_bytes() {
                [a] => return bytes[0] == *a,
                [a, b] => return bytes[0] == *a && bytes[1] == *b,
                [a, b, c] => return bytes[0] == *a && bytes[1] == *b && bytes[2] == *c,
                [a, b, c, d] => return bytes[..4] == [*a, *b, *c, *d],
                [a, b, c, d, e] => return bytes[..5] == [*a, *b, *c, *d, *e],
                [a, b, c, d, e, f] => return bytes[..6] == [*a, *b, *c, *d, *e, *f],
                [a, b, c, d, e, f, g] => return bytes[..7] == [*a, *b, *c, *d, *e, *f, *g],
                _ => {}
            }
        }
        self.as_ref() == name
    }
}

impl From<&str> for EntryName {
    #[inline(always)]
    fn from(name: &str) -> Self {
        let len = name.len();
        if len <= 7 {
            let bytes = match name.as_bytes() {
                [a] => [*a, 0, 0, 0, 0, 0, 0],
                [a, b] => [*a, *b, 0, 0, 0, 0, 0],
                [a, b, c] => [*a, *b, *c, 0, 0, 0, 0],
                [a, b, c, d] => [*a, *b, *c, *d, 0, 0, 0],
                [a, b, c, d, e] => [*a, *b, *c, *d, *e, 0, 0],
                [a, b, c, d, e, f] => [*a, *b, *c, *d, *e, *f, 0],
                [a, b, c, d, e, f, g] => [*a, *b, *c, *d, *e, *f, *g],
                _ => [0; 7],
            };
            let [a, b, c, d, e, f, g] = bytes;
            Self(NameStorage::Inline([a, b, c, d, e, f, g, len as u8]))
        } else {
            Self(NameStorage::Shared(Arc::from(name)))
        }
    }
}

impl core::ops::Deref for EntryName {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        match &self.0 {
            // The From<&str> and verified ASCII constructors both copy
            // a complete name, never splitting a UTF-8 sequence.
            NameStorage::Inline(bytes) => unsafe {
                core::str::from_utf8_unchecked(&bytes[..bytes[7] as usize])
            },
            NameStorage::Shared(name) => name,
        }
    }
}

impl core::borrow::Borrow<str> for EntryName {
    #[inline]
    fn borrow(&self) -> &str { self }
}

impl AsRef<str> for EntryName {
    #[inline]
    fn as_ref(&self) -> &str { self }
}

impl core::hash::Hash for EntryName {
    #[inline]
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.as_ref().hash(state);
    }
}

type NameMap = HashMap<EntryName, Arc<dyn Dentry>, core::hash::BuildHasherDefault<NameHasher>>;

/// A directory of small decimal names can use the name itself as a slot.
/// The index grows only on first creation in a resident directory, never
/// through the generic VFS. Bound the optional array to one page. Names
/// outside its range and noncanonical strings ("03", "+3") retain the
/// general map. No negative entries or additional strong references.
#[derive(Default)]
pub(crate) struct ChildMap {
    pub(crate) names: NameMap,
    numbered: Vec<Option<Arc<TmpDentry>>>,
    used: usize,
}

// A burst of transient directories otherwise allocates, zeroes and then
// walks the same size arrays on every cycle. Pool only *empty* indices.
// There are no child, parent or mount references in an admitted table.
// Keep the smallest indices attached for repeated single-child creates.
// Up to 32 arrays per larger size (112 KiB of slots across 64, 128 and
// 256). No heap growth on return.
#[cfg(not(feature = "smp"))]
struct EmptyIndices {
    len: usize,
    maps: [Option<Box<ChildMap>>; 32],
}

#[cfg(not(feature = "smp"))]
static EMPTY_INDICES: SpinLock<[EmptyIndices; 3]> = SpinLock::new([const {
    EmptyIndices { len: 0, maps: [const { None }; 32] }
}; 3]);

// Vacancy and occupancy count travel together, borrowing the locked map
// through publication. No second name lookup, resize or index on success.
#[cfg(not(feature = "smp"))]
pub(crate) struct NumberSlot<'a> {
    slot: &'a mut Option<Arc<TmpDentry>>,
    used: &'a mut usize,
}

#[cfg(not(feature = "smp"))]
impl NumberSlot<'_> {
    #[inline(always)]
    pub(crate) fn publish(self, child: Arc<TmpDentry>) {
        debug_assert!(self.slot.is_none());
        *self.slot = Some(child);
        *self.used += 1;
    }
}

impl ChildMap {
    #[inline(always)]
    fn expose(_child: &TmpDentry) {
        #[cfg(not(feature = "smp"))]
        _child.inner.unobserved.store(false, Ordering::Relaxed);
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn for_create(number: Option<Number>) -> Result<Box<Self>, SysError> {
        if let Some(map) = number.and_then(|n| Self::take_empty(n.0)) {
            return Ok(map);
        }
        Box::try_new(Self::default()).map_err(|_| SysError::ENOMEM)
    }

    // A directory can start at any index, including zero. Reattach
    // the smallest available array which covers that first name. Only
    // trim_empty can populate these bins. No grow or allocation here.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn take_empty(index: usize) -> Option<Box<Self>> {
        let start = Self::index_len(index).max(64).trailing_zeros() as usize - 6;
        let mut pool = EMPTY_INDICES.lock();
        let stack = pool.get_mut(start..)?.iter_mut().find(|s| s.len != 0)?;
        stack.len -= 1;
        let map = stack.maps[stack.len].take().unwrap();
        debug_assert!(map.used == 0 && map.names.is_empty() && map.numbered.len() > index
            && map.numbered.iter().all(Option::is_none));
        Some(map)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn index_len(i: usize) -> usize {
        (i + 1).next_power_of_two().max(if i < 8 { 8 } else { 64 })
    }

    #[inline(always)]
    fn number(name: &str) -> Option<usize> {
        Self::number_bytes(name.as_bytes())
    }

    #[inline(always)]
    fn number_bytes(name: &[u8]) -> Option<usize> {
        match name {
            [a @ b'0'..=b'9'] => Some((a - b'0') as usize),
            [a @ b'1'..=b'9', b @ b'0'..=b'9'] =>
                Some((a - b'0') as usize * 10 + (b - b'0') as usize),
            [a @ b'1'..=b'2', b @ b'0'..=b'9', c @ b'0'..=b'9'] => {
                let i = (a - b'0') as usize * 100 + (b - b'0') as usize * 10 + (c - b'0') as usize;
                (i < crate::config::PAGE_SIZE / size_of::<Option<Arc<dyn Dentry>>>()).then_some(i)
            }
            _ => None,
        }
    }

    // Never extend the index across a key that might already be in names.
    // A sparse first name may fall back to the general map on allocation failure.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn prepare_number(&mut self, number: Number) -> bool {
        let i = number.0;
        i < self.numbered.len() || self.grow_index(i)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn grow_index(&mut self, i: usize) -> bool {
        if !self.names.is_empty() { return false; }
        // Small directories stay small. After the initial eight entries
        // grow in chunks to avoid repeated alloc/copy/free during bursts.
        let len = Self::index_len(i);
        if self.numbered.try_reserve_exact(len - self.numbered.len()).is_err() {
            return false;
        }
        self.numbered.resize_with(len, || None);
        true
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn vacancy(&mut self, number: Number, name: &str) -> Option<NumberSlot<'_>> {
        let slot = self.numbered.get_mut(number.0)?;
        // Foreign children and aliases can be in the general map.
        if slot.is_some() || (!self.names.is_empty() && self.names.contains_key(name)) {
            return None;
        }
        Some(NumberSlot { slot, used: &mut self.used })
    }

    // Only concrete tmpfs entries live in the index. Generic dentries
    // in the same directory are kept in the named map.
    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Dentry>> {
        if !self.numbered.is_empty() {
            if let Some(Some(child)) = Self::number(name).and_then(|i| self.numbered.get(i)) {
                Self::expose(child);
                return Some(child.clone());
            }
        }
        self.names.get(name).cloned()
    }

    pub(crate) fn insert(&mut self, name: EntryName, child: Arc<dyn Dentry>) -> Option<Arc<dyn Dentry>> {
        #[cfg(not(feature = "smp"))]
        if let Some(slot) = Self::number(&name).and_then(|i| self.numbered.get_mut(i)) {
            // Links and renames can reuse an existing direct slot too.
            // A foreign dentry stays in the fallback map. Never publish
            // a second entry under the same name.
            if let Some(tmp) = child.clone().spare_leaf() {
                Self::expose(&tmp);
                if let Some(old) = slot.replace(tmp) {
                    Self::expose(&old);
                    return Some(old);
                }
                self.used += 1;
                return self.names.remove(&name);
            }
        }
        let old = self.remove_indexed(&name);
        self.names.insert(name, child).or(old)
    }

    fn remove_indexed(&mut self, name: &str) -> Option<Arc<dyn Dentry>> {
        if self.numbered.is_empty() { return None; }
        let child = self.numbered.get_mut(Self::number(name)?)?.take()?;
        Self::expose(&child);
        self.used -= 1;
        Some(child)
    }

    pub(crate) fn remove(&mut self, name: &str) -> Option<Arc<dyn Dentry>> {
        self.remove_indexed(name).or_else(|| self.names.remove(name))
    }

    fn large_and_empty(&self) -> bool {
        self.used == 0 && self.names.is_empty()
            && (self.names.capacity() > 128 || self.numbered.len() >= 128)
    }
}

// A leaf has no children. Keep the hash table outside its allocation.
pub struct Children(SpinLock<Option<Box<ChildMap>>>);

impl Children {
    fn new() -> Self { Self(SpinLock::new(None)) }

    #[inline(always)]
    pub(crate) fn lock(&self) -> impl core::ops::DerefMut<Target = Option<Box<ChildMap>>> + '_ {
        self.0.lock()
    }

    fn any(&self, mut test: impl FnMut(&(dyn Dentry + 'static), usize) -> bool) -> bool {
        let slot = self.lock();
        let Some(map) = slot.as_ref() else { return false; };
        if map.names.values().any(|child| test(child.as_ref(), Arc::strong_count(child))) { return true; }
        let busy = map.numbered.iter().flatten().any(|child| {
            ChildMap::expose(child);
            test(child.as_ref(), Arc::strong_count(child))
        });
        busy
    }
}

// A freshly created tmpfs leaf already has a concrete inode. Retain
// that type until replacement, in the same two words as an optional
// trait-object Arc. General set_inode never inherits the old variant.
pub(crate) enum InodeLink {
    Local(Option<Arc<TmpInode>>),
    Other(Arc<dyn Inode>),
}

impl InodeLink {
    #[inline]
    pub(crate) fn as_deref(&self) -> Option<&dyn Inode> {
        match self {
            Self::Local(i) => Some(i.as_deref()?),
            Self::Other(i) => Some(i.as_ref()),
        }
    }

    #[inline]
    fn cloned(&self) -> Option<Arc<dyn Inode>> {
        match self {
            Self::Local(i) => Some(i.as_ref()?.clone()),
            Self::Other(i) => Some(i.clone()),
        }
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn local(&mut self) -> Option<&mut Arc<TmpInode>> {
        match self {
            Self::Local(i) => i.as_mut(),
            Self::Other(_) => None,
        }
    }
}

/// basic dentry object
pub struct DentryInner {
    /// Name and parent change together when a tmpfs entry is renamed.
    location: SpinLock<(EntryName, Option<Weak<dyn Dentry>>)>,
    /// inode it points to
    pub(crate) inode: SpinLock<InodeLink>,
    /// children
    /// in the case of mount a fs under another fs
    /// we cannot get the child using inode
    /// thats why we need children field
    pub children: Children,
    /// state (0 = USED, 1 = UNUSED, 2 = NEGATIVE)
    pub state: AtomicU8,
    /// Fast atomic flag indicating whether `mounted` is `Some`
    pub has_mount: AtomicBool,
    /// Fast atomic flag indicating whether this dentry is the root of a mount
    pub is_mount_root_flag: AtomicBool,
    // UP private index ownership. True only for a just-created file in
    // ChildMap::numbered which has never been observed outside the map.
    // Revoke on *every* lookup, iteration and removal that can expose
    // this Arc, its inode, or a reference. The bit lives in existing
    // alignment padding and is never copied to a replacement.
    #[cfg(not(feature = "smp"))]
    unobserved: AtomicBool,
    /// A filesystem covering this directory during pathname traversal.
    pub mounted: SpinLock<Option<Arc<dyn SuperBlock>>>,
}

impl DentryInner {
    /// create a unused dentry: no children in it
    pub fn new(
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
    ) -> Self {
        let inode = SpinLock::new(InodeLink::Local(None));
        Self {
            location: SpinLock::new((EntryName::from(name), parent.map(|p| Arc::downgrade(&p)))),
            inode,
            children: Children::new(),
            state: AtomicU8::new(DentryState::UNUSED as u8),
            has_mount: AtomicBool::new(false),
            is_mount_root_flag: AtomicBool::new(false),
            #[cfg(not(feature = "smp"))]
            unobserved: AtomicBool::new(false),
            mounted: SpinLock::new(None),
        }
    }

    /// Build a positive entry privately. The directory lock publishes
    /// name, parent, state and inode together with the hash table insertion.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn positive(name: EntryName, parent: &Arc<dyn Dentry>, inode: Arc<TmpInode>) -> Self {
        Self {
            location: SpinLock::new((name, Some(Arc::downgrade(parent)))),
            inode: SpinLock::new(InodeLink::Local(Some(inode))),
            children: Children::new(),
            state: AtomicU8::new(DentryState::USED as u8),
            has_mount: AtomicBool::new(false),
            is_mount_root_flag: AtomicBool::new(false),
            #[cfg(not(feature = "smp"))]
            unobserved: AtomicBool::new(false),
            mounted: SpinLock::new(None),
        }
    }

    pub fn set_mounted(&self, sb: Option<Arc<dyn SuperBlock>>) {
        invalidate_parent();
        let is_some = sb.is_some();
        if let Some(ref new_sb) = sb {
            new_sb.root().dentry_inner().is_mount_root_flag.store(true, Ordering::Release);
        }
        let old = core::mem::replace(&mut *self.mounted.lock(), sb);
        if let Some(old_sb) = old {
            old_sb.root().dentry_inner().is_mount_root_flag.store(false, Ordering::Release);
        }
        self.has_mount.store(is_some, Ordering::Release);
    }

    pub(crate) fn parent_dentry(&self) -> Option<Arc<dyn Dentry>> {
        self.location.lock().1.as_ref().and_then(Weak::upgrade)
    }
}

/// dentry method that all fs need to implement
pub trait Dentry: Send + Sync {
    // Only TmpDentry opts into recycling. No other implementation may
    // carry private state across a name or mount change.
    #[cfg(not(feature = "smp"))]
    fn spare_leaf(self: Arc<Self>) -> Option<Arc<TmpDentry>> { None }
    #[cfg(not(feature = "smp"))]
    fn owned_tmp_entry(&mut self) -> Option<&mut DentryInner> { None }

    /// Install open flags before publishing the descriptor. Backends that
    /// create a fresh object can set the flags in its constructor.
    fn open_with_flags(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        let file = self.open(flags)?;
        file.set_flags(flags);
        Some(file)
    }
    /// get the inner dentry
    fn dentry_inner(&self) -> &DentryInner;
    fn bind_backing(&self) -> Option<Arc<dyn Dentry>> { None }
    /// construct a new Self type dentry
    fn new(
        &self,
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
    ) -> Arc<dyn Dentry>;
    /// open the inode it points as File
    fn open(self: Arc<Self>, _flags: OpenFlags) -> Option<Arc<dyn File>> {
        todo!()
    }
    /// get the inode it points to
    fn inode(&self) -> Option<Arc<dyn Inode>> {
       self.dentry_inner().inode.lock().cloned()
    }
    /// set the inode it points to
    fn set_inode(&self, inode: Arc<dyn Inode>) {
        log::debug!("dentry: {} set inode", self.path());
        {
            let mut slot = self.dentry_inner().inode.lock();
            if slot.as_deref().is_some() {
                warn!("[Dentry] trying to replace inode with {:?}", self.name());
            }
            *slot = InodeLink::Other(inode);
        }
        self.dentry_inner().state.store(DentryState::USED as u8, Ordering::Release);
    }
    /// clear the inode, now it doesnt have a inode
    fn clear_inode(&self) {
        log::debug!("dentry: {} clear inode", self.path());
        *self.dentry_inner().inode.lock() = InodeLink::Local(None);
        self.set_state(DentryState::NEGATIVE);
    }
    /// tidier way to get parent
    fn parent(&self) -> Option<Arc<dyn Dentry>> {
        self.dentry_inner().parent_dentry()
    }
    /// get all children
    fn children(&self) -> BTreeMap<String, Arc<dyn Dentry>> {
        // Keep directory enumeration deterministic, without tree walks on
        // every path lookup, insertion and removal.
        let slot = self.dentry_inner().children.lock();
        let Some(map) = slot.as_ref() else { return BTreeMap::new(); };
        let mut result: BTreeMap<_, _> = map.names.iter()
            .map(|(name, entry)| (name.to_string(), entry.clone())).collect();
        for (i, entry) in map.numbered.iter().enumerate() {
            if let Some(child) = entry {
                ChildMap::expose(child);
                result.insert(i.to_string(), child.clone());
            }
        }
        result
    }
    /// get a child
    fn get_child(&self, name: &str) -> Option<Arc<dyn Dentry>> {
        self.dentry_inner().children.lock().as_ref()?.get(name)
    }
    /// Reserve before publishing a new tmpfs inode. Do not allow table
    /// growth to turn a recoverable allocation failure into a kernel panic.
    fn reserve_child(&self) -> Result<(), SysError> {
        let mut slot = self.dentry_inner().children.lock();
        if slot.is_none() {
            *slot = Some(Box::try_new(ChildMap::default()).map_err(|_| SysError::ENOMEM)?);
        }
        slot.as_mut().unwrap().names.try_reserve(1).map_err(|_| SysError::ENOMEM)
    }
    /// add a child
    fn add_child(&self, child: Arc<dyn Dentry>) {
        let name = child.name_key();
        if self.dentry_inner().children.lock().get_or_insert_with(Default::default).insert(name, child).is_some() {
            invalidate_parent();
        }
    }
    /// Remove the published name from this directory.
    fn remove_child(&self, name: &str) {
        let mut slot = self.dentry_inner().children.lock();
        let Some(children) = slot.as_mut() else { return };
        let removed = children.remove(name);
        if children.large_and_empty() {
            *slot = None;
        }
        drop(slot);
        // Also invalidate paths removed through a backing directory
        // instead of the top-level rmdir/rename helpers.
        #[cfg(not(feature = "smp"))]
        if removed.is_some() { invalidate_parent(); }
        drop(removed);
    }
    fn name_key(&self) -> EntryName {
        self.dentry_inner().location.lock().0.clone()
    }
    fn name(&self) -> String {
        self.name_key().to_string()
    }
    /// compare name without cloning a heap String
    fn name_eq(&self, expected: &str) -> bool {
        self.dentry_inner().location.lock().0.as_ref() == expected
    }
    fn location_key(&self) -> (EntryName, Option<Arc<dyn Dentry>>) {
        let location = self.dentry_inner().location.lock();
        (location.0.clone(), location.1.as_ref().and_then(Weak::upgrade))
    }
    fn location(&self) -> (String, Option<Arc<dyn Dentry>>) {
        let location = self.dentry_inner().location.lock();
        (location.0.to_string(), location.1.as_ref().and_then(Weak::upgrade))
    }
    fn relocate(&self, parent: &Arc<dyn Dentry>, name: String) {
        invalidate_parent();
        *self.dentry_inner().location.lock() = (EntryName::from(name.as_str()), Some(Arc::downgrade(parent)));
    }
    /// get the state
    #[inline]
    fn state(&self) -> DentryState {
        match self.dentry_inner().state.load(Ordering::Acquire) {
            0 => DentryState::USED,
            1 => DentryState::UNUSED,
            _ => DentryState::NEGATIVE,
        }
    }
    /// set the state
    #[inline]
    fn set_state(&self, state: DentryState) {
        self.dentry_inner().state.store(state as u8, Ordering::Release);
    }
    /// determine if negative dentry
    #[inline]
    fn is_negative(&self) -> bool {
        self.dentry_inner().state.load(Ordering::Acquire) == DentryState::NEGATIVE as u8
    }
    /// get the absolute path of the dentry
    fn path(&self) -> String {
        let (name, parent) = self.location();
        if let Some(p) = parent {
            let p_path = p.path();
            if p_path == "/" {
                p_path + &name
            } else {
                p_path + "/" + &name
            }
        } else {
            // no parent: at the root
            String::from("/")
        }
    }
    /// Look up a virtual child that should not be retained in the directory cache.
    fn lookup_uncached_child(self: Arc<Self>, _name: &str) -> Option<Arc<dyn Dentry>> {
        None
    }

    /// A complete in-memory directory needs no second search after a miss.
    fn children_resident(&self) -> bool { false }
    // Only directories with persistent child identities can form a prefix.
    fn stable_children(&self) -> bool { false }

    /// Resolve a name missing from the child map. Backends with a direct
    /// lookup can avoid building a directory listing just to test one name.
    fn populate_child(self: Arc<Self>, _name: &str) -> Result<(), SysError> {
        self.load_child_dentry().map(|_| ())
    }

    /// load all child dentry 
    /// can also be use to update
    /// since the on-disk fs dentry dont know child until lookup by inode
    /// we assert that only dir dentry will call this method
    /// it will insert into DCACHE by the way
    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        Err(SysError::ENOTDIR)
    }
    /// create a negative child which share the same type with self
    /// if self is a directory, return error
    fn new_neg_dentry(self: Arc<Self>, _name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        todo!()
    }
}

impl dyn Dentry {
    pub(crate) fn mounted_view(self: Arc<Self>) -> Arc<Self> {
        if let Some(root) = super::bind::mounted_at(self.as_ref()) {
            return root;
        }
        if !self.dentry_inner().has_mount.load(Ordering::Acquire) {
            return self;
        }
        let root = self.dentry_inner().mounted.lock().as_ref().map(|sb| sb.root());
        root.unwrap_or(self)
    }

    pub fn is_mount_root(&self) -> bool {
        self.dentry_inner().is_mount_root_flag.load(Ordering::Acquire)
            || super::bind::cover_of(self).is_some()
    }

    pub fn has_active_children(&self) -> bool {
        if self.bind_backing().is_none() {
            return self.dentry_inner().children.any(|child, _| !child.is_negative());
        }
        self.children().values().any(|child| !child.is_negative())
    }

    pub fn contains_mount(&self) -> bool {
        self.is_mount_root() || self.children_contain_mount()
    }

    fn children_contain_mount(&self) -> bool {
        self.dentry_inner().children.any(|child, _| {
            child.dentry_inner().mounted.lock().is_some()
                || super::bind::mounted_at(child).is_some() || child.children_contain_mount()
        })
    }

    pub fn mount_tree_busy(&self) -> bool {
        // A lookup accelerator must never count as a live directory
        // owner. Release the sole cached parent before inspecting counts.
        invalidate_parent();
        self.descendants_busy()
    }

    fn descendants_busy(&self) -> bool {
        self.dentry_inner().children.any(|child, owners| {
            owners > 1
                || child.dentry_inner().mounted.lock().is_some()
                || super::bind::mounted_at(child).is_some()
                || child.descendants_busy()
        })
    }

    
    /// find the dentry by given path
    /// first look up the dcache
    /// if missed, try to search, start from this dentry
    /// only return USED dentry, panic on invalid path
    pub fn find(self: &Arc<Self>, path: &str) -> Result<Option<Arc<dyn Dentry>>, SysError> {
        // the path should be relative!
        let path = path.trim_start_matches("/");
        let current = self.clone();
        if path.is_empty() {
            return Ok(Some(current))
        }
        // A missing parent and a missing final component are both a
        // negative lookup for callers probing optional files (e.g. init).
        let dentry = match current.walk(path) {
            Err(SysError::ENOENT) => return Ok(None),
            result => result?,
        };
        if dentry.state() == DentryState::NEGATIVE {
            info!("[DENTRY] invalid path! {}", dentry.path());
            Ok(None)
        } else {
            Ok(Some(dentry))
        }
    }

    /// walk and search the dentry using the given related path(ex. a/b/c)
    /// construct the dentry tree along the way
    /// walk start from the current entry, recrusivly
    /// once find the target dentry or reach unexisted path, return
    /// if find, should return a USED dentry
    /// if not find, should return a NEGATIVE dentry
    pub fn walk(self: Arc<Self>, path: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let mut current = self;
        let mut parts = path.split('/').filter(|s| !s.is_empty() && *s != ".").peekable();
        while let Some(name) = parts.next() {
            if let Some(child) = current.get_child(name) {
                current = child.mounted_view();
                continue;
            }
            #[cfg(not(feature = "smp"))]
            if current.children_resident() {
                // Creation may materialize only the final component.
                if parts.peek().is_some() { return Err(SysError::ENOENT); }
                return current.new_neg_dentry(name);
            }
            if let Some(child) = current.clone().lookup_uncached_child(name) {
                current = child.mounted_view();
                continue;
            }
            current.clone().populate_child(name)?;
            if let Some(child) = current.get_child(name) {
                current = child.mounted_view();
            } else {
                if parts.peek().is_some() { return Err(SysError::ENOENT); }
                return current.new_neg_dentry(name);
            }
        }
        Ok(current)
    }

    /// follow the link and jump until reach the first NOT link Inode or reach the max depth
    /// need to translate runtime
    pub fn follow(self: Arc<Self>) -> Result<Arc<dyn Dentry>, SysError> {
        const MAX_LINK_DEPTH: usize = 40;
        let mut current = self;

        for _ in 0..MAX_LINK_DEPTH {
            if current.state() == DentryState::NEGATIVE {
                log::debug!("reach a neg path {}, return", current.path());
                return Ok(current)
            }

            let inode = current.inode().ok_or(SysError::ENOENT)?;
            if let Some(target) = inode.magic_link() {
                return Ok(target);
            }
            let mode = inode.inode_inner().mode();
            // log::info!("[walk] mode {:?}", mode);
            if mode.contains(InodeMode::LINK) {
                // follow to the next
                let path =  current.inode().unwrap().readlink()?;
                log::debug!("path: {}", path);
                let new_path;
                if path.starts_with("/") {
                    new_path = path;
                } else {
                    let parent = current.parent().unwrap().path();
                    new_path = rel_path_to_abs(&parent, &path).ok_or(SysError::ENOENT)?;
                }
                let new_dentry = global_find_dentry(&new_path)?;
                current = new_dentry;
            } else {
                return Ok(current)
            }
        }
        Err(SysError::ELOOP)
    }
}



#[repr(u8)]
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
/// dentry state
pub enum DentryState {
    #[default]
    /// USED: the path is valid
    USED = 0,
    /// UNUSED: maybe init state
    UNUSED = 1,
    /// NEGATIVE: the path is invalid
    NEGATIVE = 2,
}

#[allow(unused)]
/// dcache: dentry cache to speed up dentry looking
/// when open a file, need to add the related dentry to cache
/// when close a file, remove it in the cache
/// every used or negative dentry should be in cache
/// the key is the absolute path of the dentry
/// the value is the dentry
pub static DCACHE: SpinLock<BTreeMap<String, Arc<dyn Dentry>>> = 
    SpinLock::new(BTreeMap::new());


// Keep a single resolved non-mount directory. Unlink borrows it only
// under RESIDENT, without a Weak upgrade and a release per child.
// Removal, rename, mount transitions and idle checks purge the hint.
#[cfg(not(feature = "smp"))]
type HintMount = (Weak<dyn SuperBlock>, Arc<core::sync::atomic::AtomicU32>);

#[cfg(not(feature = "smp"))]
struct ParentHint {
    path: String,
    dir: Arc<TmpDentry>,
    // Only a concrete tmpfs parent is eligible for a pooled create. Keep
    // its type once per resolved directory and check identity on every hit.
    directory: Option<Arc<crate::fs::tmpfs::inode::TmpInode>>,
    // Traversal edge that actually resolved the last component. The
    // dentry's own parent can differ after a bind, so never infer it.
    ancestor: Option<Weak<dyn Dentry>>,
    // A weak identity and the same atomic word used by remount. Neither
    // pins the mount. A moved or foreign inode must recheck its own mount.
    mount: Option<HintMount>,
    // First 56 bytes of path with the final separator, zero-padded.
    words: [u64; 7],
    mask: u64,
    shift: u32,
}

#[cfg(not(feature = "smp"))]
impl ParentHint {
    #[inline(never)]
    fn new(path: &str, dir: &Arc<TmpDentry>, ancestor: Option<&Arc<dyn Dentry>>,
        mut storage: String) -> Self {
        let n = path.len();
        let mut bytes = [0u8; 56];
        if n < bytes.len() {
            bytes[..n].copy_from_slice(path.as_bytes());
            bytes[n] = b'/';
        }
        storage.clear();
        storage.push_str(path);
        Self {
            path: storage,
            dir: dir.clone(),
            directory: dir.inode().and_then(|i| i.downcast_arc::<crate::fs::tmpfs::inode::TmpInode>().ok()),
            ancestor: ancestor.map(Arc::downgrade),
            mount: dir.inode().and_then(|inode| {
                let weak = inode.inode_inner().super_block.as_ref()?;
                Some((weak.clone(), weak.upgrade()?.inner().shared_flags()))
            }),
            words: core::array::from_fn(|i| u64::from_le_bytes(bytes[8*i..8*i+8].try_into().unwrap())),
            mask: u64::MAX >> (56 - 8 * (n & 7)),
            shift: ((n + 1) & 7) as u32 * 8,
        }
    }

    /// Compare the resolved prefix and extract the name in one pass.
    /// The caller holds a verified, aligned 64-byte read window on UP.
    /// No reference to userspace survives the loads. The final two
    /// words overlap the separator and the name, so read each once.
    #[inline(always)]
    fn leaf(&self, words: &[u64; 8]) -> Option<u64> {
        // A prefix spanning half the read window is common for nested
        // directories. Test that bucket directly, avoiding a jump table
        // and keeping the less common wide comparisons out of line. Each
        // bucket checks every parent byte through the separator.
        let bucket = self.path.len() >> 3;
        if bucket == 4 { return self.leaf_at::<4>(words); }
        self.other_leaf(words, bucket)
    }

    #[inline(never)]
    fn other_leaf(&self, words: &[u64; 8], bucket: usize) -> Option<u64> {
        match bucket {
            0 => self.leaf_at::<0>(words),
            1 => self.leaf_at::<1>(words),
            2 => self.leaf_at::<2>(words),
            3 => self.leaf_at::<3>(words),
            5 => self.leaf_at::<5>(words),
            6 => self.leaf_at::<6>(words),
            _ => None,
        }
    }

    #[inline(always)]
    fn leaf_at<const I: usize>(&self, words: &[u64; 8]) -> Option<u64> {
        // Each constant-sized comparison can reject a mismatch without
        // loading all following words. This also shortens live ranges
        // across the common directory-to-directory transition.
        let mut j = 0;
        while j < I {
            if u64::from_le(words[j]) != self.words[j] { return None; }
            j += 1;
        }
        // The stored final prefix word is zero above the separator.
        // XOR both checks the masked portion and strips it from the
        // remainder. At an exact word boundary mask covers all bits,
        // hence remainder == 0 and wrapping_shl(64) selects next as-is.
        let remainder = u64::from_le(words[I]) ^ self.words[I];
        if remainder & self.mask != 0 { return None; }
        let next = u64::from_le(words[I + 1]);
        let shift = self.shift;
        Some((remainder >> shift) | next.wrapping_shl(64 - shift))
    }

}

#[cfg(not(feature = "smp"))]
#[repr(C)]
struct ResidentState {
    hint: Option<ParentHint>,
    spares: FreeLeaves,
}

pub(crate) fn invalidate_parent() {
    #[cfg(not(feature = "smp"))]
    {
        let old = RESIDENT.lock().hint.take();
        drop(old);
    }
}

// On these targets generic memcmp may visit one byte at a time. Compare
// aligned prefixes in machine words, preserving exact equality for all tails.
#[cfg(not(feature = "smp"))]
#[inline]
fn same_parent(a: &str, b: &str) -> bool {
    same_parent_bytes(a.as_bytes(), b.as_bytes())
}

#[cfg(not(feature = "smp"))]
#[inline]
fn same_parent_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    let mut n = 0;
    if (a.as_ptr() as usize | b.as_ptr() as usize) & 7 == 0 {
        while n + 8 <= a.len() {
            unsafe {
                if a.as_ptr().add(n).cast::<u64>().read() != b.as_ptr().add(n).cast::<u64>().read() {
                    return false;
                }
            }
            n += 8;
        }
        // Both addresses remain naturally aligned at each step. Never
        // read past the prefix, even at a page boundary.
        unsafe {
            if n + 4 <= a.len() {
                if a.as_ptr().add(n).cast::<u32>().read() != b.as_ptr().add(n).cast::<u32>().read() {
                    return false;
                }
                n += 4;
            }
            if n + 2 <= a.len() {
                if a.as_ptr().add(n).cast::<u16>().read() != b.as_ptr().add(n).cast::<u16>().read() {
                    return false;
                }
                n += 2;
            }
        }
        return n == a.len() || a[n] == b[n];
    }
    a == b
}

#[cfg(not(feature = "smp"))]
#[inline]
pub(crate) fn resident_parent(prefix: &str) -> Option<Arc<dyn Dentry>> {
    if let Some(hint) = RESIDENT.lock().hint.as_ref() {
        if same_parent(&hint.path, prefix) && !hint.dir.is_negative() {
            return Some(hint.dir.clone());
        }
    }
    walk_resident_parent(prefix)
}

// On sibling changes, repeat only the last edge of the previous walk.
// A hint comes exclusively from a fully validated dot-free prefix and is
// invalidated on directory removal, replacement, move and mount changes.
// Keep the strong reference local to resolution and never hold RESIDENT
// across a child lookup or a virtual call.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn sibling_start(prefix: &str) -> Option<(Arc<dyn Dentry>, &str)> {
    let (base, name) = crate::utils::split_parent(prefix)?;
    if name.is_empty() || name == "." || name == ".." { return None; }
    let ancestor = {
        let state = RESIDENT.lock();
        let hint = state.hint.as_ref()?;
        let (old_base, old_name) = crate::utils::split_parent(&hint.path)?;
        if old_name.is_empty() || !same_parent(old_base, base) { return None; }
        hint.ancestor.as_ref()?.upgrade()?
    };
    if ancestor.is_negative() || ancestor.dentry_inner().has_mount.load(Ordering::Acquire)
        || super::bind::mounted_at(ancestor.as_ref()).is_some() {
        return None;
    }
    Some((ancestor, name))
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn walk_resident_parent(prefix: &str) -> Option<Arc<dyn Dentry>> {
    let (mut dir, suffix) = match sibling_start(prefix) {
        Some(edge) => edge,
        None => (DCACHE.lock().get("/")?.clone(), prefix),
    };
    let mut ancestor = None;
    for part in suffix.split('/').filter(|part| !part.is_empty()) {
        if part == "." || part == ".." || !dir.stable_children() {
            return None;
        }
        let next = dir.get_child(part)?;
        if next.is_negative() || next.dentry_inner().has_mount.load(Ordering::Acquire)
            || super::bind::mounted_at(next.as_ref()).is_some() {
            return None;
        }
        ancestor = Some(dir);
        dir = next;
    }
    if !dir.children_resident() || !dir.inode()?.inode_type().is_dir() {
        return None;
    }
    // Mount idle checks count a root before traversing its subtree.
    // Never retain a root, a covered directory or a bound alias here.
    let dir = dir.spare_leaf()?;
    if dir.inner.is_mount_root_flag.load(Ordering::Acquire)
        || dir.inner.has_mount.load(Ordering::Acquire) || super::bind::has_bindings()
    {
        invalidate_parent();
        return Some(dir);
    }
    let old = RESIDENT.lock().hint.take();
    let storage = old.map_or_else(String::new, |hint| hint.path);
    let hint = ParentHint::new(prefix, &dir, ancestor.as_ref(), storage);
    RESIDENT.lock().hint = Some(hint);
    Some(dir)
}

// A bounded slab of detached, empty tmpfs leaves. Capacity includes the
// two buddy blocks (128 + 256 bytes) and one thin pointer per slot. The
// heap name and data pages are released on unlink. The two weak links
// can keep their allocation headers alive, never the parent or mount.
// Both are revalidated at reuse. Cap retention at one pair per slot.
// Prove unique ownership under the directory lock. Only detached
// entries with no live data or accounting charge reach this pool.
// Permit one further doubling for large batches. The static slots use
// 128 KiB on 64-bit targets. At capacity, the two leaf allocations per
// slot occupy at most 6 MiB, excluding the old weak link targets.
#[cfg(not(feature = "smp"))]
const LEAF_LIMIT: usize = 16 * 1024;

// A static stack owns [0,len); never expose slots or replace an
// occupied one. ManuallyDrop suppresses implicit drop glue on push.
// Pop transfers the Arc back to normal RAII without touching its count.
#[cfg(not(feature = "smp"))]
#[repr(C)]
struct FreeLeaves {
    len: usize,
    limit: usize,
    slots: [Option<core::mem::ManuallyDrop<Arc<TmpDentry>>>; LEAF_LIMIT],
}

// On UP unlink already holds the hint guard from the directory check
// until the removal is complete. Reuse that guard for a single push.
// Creation releases the hint before entering the directory and obtains
// the guard only to pop. Neither path can suspend while locked.
#[cfg(not(feature = "smp"))]
static RESIDENT: SpinLock<ResidentState> = SpinLock::new(ResidentState {
    hint: None,
    spares: FreeLeaves { len: 0, limit: 0, slots: [const { None }; LEAF_LIMIT] },
});

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn store_spare(pool: &mut FreeLeaves, child: Arc<TmpDentry>) {
    let n = pool.len;
    if n == pool.limit && !admit_more(pool) { return; }
    assert!(pool.slots[n].is_none());
    pool.slots[n] = Some(core::mem::ManuallyDrop::new(child));
    pool.len = n + 1;
}

// Check headroom only at the existing admission boundaries. Keep
// allocator calls outside the register set needed by a normal push.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn admit_more(pool: &mut FreeLeaves) -> bool {
    if pool.len == LEAF_LIMIT || !crate::mm::allocator::heap_allocator::metadata_headroom() {
        return false;
    }
    pool.limit = (pool.len * 2).clamp(64, LEAF_LIMIT);
    true
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn pop_leaf(pool: &mut FreeLeaves) -> Option<Arc<TmpDentry>> {
    let n = pool.len.checked_sub(1)?;
    let child = pool.slots[n].take()?;
    pool.len = n;
    Some(core::mem::ManuallyDrop::into_inner(child))
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn reuse_leaf(key: EntryName, parent: &Arc<dyn Dentry>, mount: &Weak<dyn SuperBlock>,
    mode: InodeMode, uid: u32, gid: u32) -> Result<(Arc<TmpDentry>, Arc<dyn Inode>), EntryName>
{
    let Some(child) = pop_leaf(&mut RESIDENT.lock().spares) else { return Err(key); };
    reset_child(child, key, Arc::as_ptr(parent), || Arc::downgrade(parent), mount, mode, uid, gid,
        super::inode::filesystem_time(), false, Arc::clone).map(|(child, inode)| (child, inode as Arc<dyn Inode>))
}

// Keep the parent borrowed through the normal locked lookup. Only a move
// to a different directory needs to manufacture a new weak reference.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn reset_child<T>(mut child: Arc<TmpDentry>, key: EntryName, parent: *const dyn Dentry,
    rebind: impl FnOnce() -> Weak<dyn Dentry>, mount: &Weak<dyn SuperBlock>,
    mode: InodeMode, uid: u32, gid: u32, stamp: crate::timer::ffi::TimeSpec,
    indexed_private: bool, capture: impl FnOnce(&Arc<TmpInode>) -> T) -> Result<(Arc<TmpDentry>, T), EntryName>
{
    // SAFETY: recycle_indexed and detach_unique both require exclusive
    // dentry and inode Arcs. Named slots recheck after narrowing the
    // trait object. Neither Arc is exposed while pooled.
    debug_assert!(Arc::get_mut(&mut child).is_some());
    let entry = &mut unsafe { Arc::get_mut_unchecked(&mut child) }.inner;
    let Some(inode) = entry.inode.get_mut().local() else { return Err(key); };
    debug_assert!(Arc::get_mut(inode).is_some());
    let tmp = unsafe { Arc::get_mut_unchecked(inode) };
    tmp.reset_leaf(mount, mode, uid, gid, stamp);
    let (old_key, old_parent) = entry.location.get_mut();
    // Transfer the new key exactly once. The retired inline name need
    // not be copied back to the caller and dropped there.
    *old_key = key;
    if !old_parent.as_ref().is_some_and(|old| core::ptr::addr_eq(old.as_ptr(), parent)) {
        *old_parent = Some(rebind());
    }
    *entry.state.get_mut() = DentryState::USED as u8;
    // Only the resident, direct-index insertion retains both unique
    // objects without exposing them through a normal file description.
    *entry.unobserved.get_mut() = indexed_private;
    let token = capture(inode);
    Ok((child, token))
}

// UP, IRQs masked. Borrow the resolved directory directly, keeping its
// identity, free-leaf stack, child slot and inode stable until publication.
// The only caller supplies ordinary creation attributes and a prepared
// file shell. It cannot suspend, invalidate a parent, or reenter RESIDENT.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn create_cached(words: &[u64; 8], requested: u32, proof: &mut [usize; 16],
    attrs: impl FnOnce(&TmpInode) -> (InodeMode, u32, u32))
    -> Option<()>
{
    let mut state = RESIDENT.lock();
    let ResidentState { hint, spares } = &mut *state;
    let parent = hint.as_mut()?;
    let word = current_leaf(parent, words)?;
    let entry = &parent.dir.inner;
    if parent.dir.is_negative() || spares.len == 0 { return None; }
    let (owner, live) = parent.mount.as_ref()?;
    if live.load(Ordering::Acquire) & super::fstype::MountFlags::MS_RDONLY.bits() != 0 {
        return None;
    }
    let mut slot = entry.children.lock();
    let number = window_index(word);
    if slot.is_none() {
        *slot = Some(ChildMap::take_empty(number?)?);
    }
    let map = slot.as_mut()?;
    // Do not carry the hash table's vacant-entry handle and key through
    // indexed creation. Both routes reserve a vacancy before consuming
    // a spare or publishing a descriptor token.
    let Some(index) = number else {
        return create_named(&mut map.names, word, |packed| {
            prepare_cached(parent, owner, spares, requested, proof, attrs, packed, false)
        });
    };
    let slot = map.numbered.get_mut(index)?;
    if slot.is_some() { return None; }
    if !map.names.is_empty() && !absent_from_names(&map.names, word) { return None; }
    let packed = decimal_key(index)?;
    let child = prepare_cached(parent, owner, spares, requested, proof, attrs, packed, true)?;
    // Full publication resolves through get(), which revokes the
    // private mark. Otherwise close discards the only transient token.
    NumberSlot { slot, used: &mut map.used }.publish(child);
    Some(())
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn absent_from_names(names: &NameMap, word: u64) -> bool {
    leaf_name(&word.to_le_bytes()).is_some_and(|name| !names.contains_key(name))
}

// window_index accepts only canonical decimals including their NUL.
// Each index therefore has exactly one zero-padded inline key. Build
// those at compile time, keeping all bytes after the user's NUL out.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn decimal_key(index: usize) -> Option<[u8; 8]> {
    const COUNT: usize = crate::config::PAGE_SIZE / size_of::<Option<Arc<dyn Dentry>>>();
    static KEYS: [u64; COUNT] = {
        let mut keys = [0; COUNT];
        let mut i = 0;
        while i < keys.len() {
            let mut key = [0; 8];
            let len = if i < 10 { 1 } else if i < 100 { 2 } else { 3 };
            key[7] = len as u8;
            let mut n = i;
            let mut pos = len;
            while pos != 0 {
                pos -= 1;
                key[pos] = b'0' + (n % 10) as u8;
                n /= 10;
            }
            keys[i] = u64::from_le_bytes(key);
            i += 1;
        }
        keys
    };
    KEYS.get(index).map(|key| key.to_le_bytes())
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn create_named(names: &mut NameMap, word: u64,
    prepare: impl FnOnce([u8; 8]) -> Option<Arc<TmpDentry>>) -> Option<()>
{
    use hashbrown::hash_map::RawEntryMut;
    let bytes = word.to_le_bytes();
    let name = leaf_name(&bytes)?;
    if names.len() >= names.capacity() { return None; }
    let hash = name_hash(name.as_bytes());
    let RawEntryMut::Vacant(v) = names.raw_entry_mut()
        .from_hash(hash, |key| key.matches_name(name)) else { return None; };
    let len = name.len();
    let padded = word & ((1u64 << (len * 8)) - 1);
    let packed = (padded | ((len as u64) << 56)).to_le_bytes();
    let child = prepare(packed)?;
    v.insert_hashed_nocheck(hash, EntryName(NameStorage::Inline(packed)), child);
    Some(())
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn prepare_cached(parent: &ParentHint, owner: &Weak<dyn SuperBlock>, spares: &mut FreeLeaves,
    requested: u32, proof: &mut [usize; 16], attrs: impl FnOnce(&TmpInode) -> (InodeMode, u32, u32),
    packed: [u8; 8], indexed_private: bool) -> Option<Arc<TmpDentry>>
{
    let entry = &parent.dir.inner;
    // Only the uninterrupted UP name vector can reuse this calculation.
    // No operation in that vector changes credentials, umask, topology,
    // or the parent's attributes. A timer, fault or any other syscall
    // revokes the proof. Keep the exact name, mount flags, vacancy, and
    // the new file's own identity/timestamps live on every call.
    let tag = Arc::as_ptr(&parent.dir) as usize;
    let (mode, uid, gid) = if proof[2] == tag && proof[3] == requested as usize {
        (InodeMode::from_bits_truncate(proof[4] as u32), proof[5] as u32, proof[6] as u32)
    } else {
        let directory = entry.inode.lock();
        let dir = parent.directory.as_ref()?;
        if !core::ptr::addr_eq(Arc::as_ptr(dir), core::ptr::from_ref(directory.as_deref()?))
            || !dir.unmetered_dir() || !Weak::ptr_eq(dir.inode_inner().super_block.as_ref()?, owner) {
            return None;
        }
        let (mode, uid, gid) = attrs(dir.as_ref());
        proof[2] = tag;
        proof[3] = requested as usize;
        proof[4] = mode.bits() as usize;
        proof[5] = uid as usize;
        proof[6] = gid as usize;
        (mode, uid, gid)
    };
    // Never fall into the allocating constructor from the resident vector.
    // On this uninterrupted UP path the mount cannot be torn down
    // between the liveness check and insertion. A recycled inode only
    // needs a weak owner, and usually already has the right one.
    if owner.strong_count() == 0 { return None; }
    let key = EntryName(NameStorage::Inline(packed));
    let child = pop_leaf(spares)?;
    let (child, inode) = reset_child(child, key, Arc::as_ptr(&parent.dir) as *const dyn Dentry,
        || -> Weak<dyn Dentry> { Arc::<TmpDentry>::downgrade(&parent.dir) },
        owner, mode, uid, gid, super::inode::resident_time(proof), indexed_private, Arc::as_ptr).ok()?;
    // Both child and inode remain owned by this exact directory entry.
    // The active description admits only write and close. All other
    // operations publish it before they can change the tree or hint.
    proof[13] = u64::from_le_bytes(packed) as usize;
    proof[14] = inode as usize;
    Some(child)
}

// No user memory accesses: reconstruct from the exact private name and
// parent at creation. Only called on a full UP trap before IRQs, faults,
// signals, scheduling and descriptor or namespace operations can run.
#[cfg(not(feature = "smp"))]
#[inline(never)]
pub(crate) fn open_published(proof: &[usize; 16], flags: OpenFlags)
    -> Arc<crate::fs::tmpfs::file::TmpFile>
{
    use crate::fs::tmpfs::file::TmpFile;
    // The stored inline key ends with its length. Restore the NUL
    // here only when a staged fd actually needs a public file object.
    let mut bytes = (proof[13] as u64).to_le_bytes();
    bytes[7] = 0;
    let state = RESIDENT.lock();
    let parent = state.hint.as_ref().unwrap();
    let child = parent.dir.get_child(leaf_name(&bytes).unwrap()).unwrap();
    let inode = child.inode().unwrap();
    assert_eq!(Arc::as_ptr(&inode) as *const () as usize, proof[14]);
    let mount = parent.mount.as_ref().unwrap().0.upgrade().unwrap();
    let file = TmpFile::reserve_spare().unwrap()(child, flags, inode, mount);
    file.set_pos(proof[15]);
    file
}

// The caller has checked the entire 64-byte window on one user page,
// and no other process can run on this core. Compare only exact,
// already-resolved parents. A mismatch leaves the ordinary path intact.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn short_child(words: &[u64; 8]) -> Option<(Arc<dyn Dentry>, [u8; 8])> {
    let hint = RESIDENT.lock();
    let parent = hint.hint.as_ref()?;
    let leaf = parent.leaf(words)?;
    if parent.dir.is_negative() { return None; }
    Some((parent.dir.clone(), leaf.to_le_bytes()))
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn leaf_name(leaf: &[u8; 8]) -> Option<&str> {
    // Detect the first zero byte in parallel. A borrow can also set
    // bits after it, which never affects the least significant match.
    let word = u64::from_le_bytes(*leaf);
    let zero = |b: u64| b.wrapping_sub(0x0101_0101_0101_0101) & !b & 0x8080_8080_8080_8080;
    let end = zero(word);
    if end == 0 { return None; }
    let len = (end.trailing_zeros() / 8) as usize;
    if len == 0 { return None; }
    let before = (1u64 << (8 * len)) - 1;
    if (zero(word ^ 0x2f2f_2f2f_2f2f_2f2f) | (word & 0x8080_8080_8080_8080)) & before != 0 {
        return None;
    }
    // All bytes of the bounded name were checked for ASCII above.
    let name = unsafe { core::str::from_utf8_unchecked(&leaf[..len]) };
    if name == "." || name == ".." { return None; }
    Some(name)
}

// Move the resident hint to a sibling without leaving the non-sleeping
// entry. Only the final directory component may differ. Check the full
// shared prefix, both separators and both components from this call's
// verified window. No references into the user buffer survive the walk.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn sibling_leaf(hint: &mut ParentHint, words: &[u64; 8]) -> Option<u64> {
    let (base, old) = crate::utils::split_parent(&hint.path)?;
    if base.is_empty() || old.is_empty() || old == "." || old == ".." { return None; }
    let start = base.len() + 1;
    if start > 48 || super::bind::has_bindings() { return None; }
    // SAFETY: a byte view of the same checked 64-byte window.
    let bytes = unsafe { &*(words.as_ptr().cast::<[u8; 64]>()) };
    if bytes[start - 1] != b'/' || !same_parent_bytes(&bytes[..base.len()], base.as_bytes()) {
        return None;
    }
    let len = bytes[start..start + 8].iter().position(|&c| c == b'/')?;
    let end = start + len;
    if len == 0 || end > 55 || end > hint.path.capacity() { return None; }
    let part = &bytes[start..end];
    if part == b"." || part == b".." || part.iter().any(|&c| c == 0 || !c.is_ascii()) {
        return None;
    }
    let leaf = u64::from_le_bytes(bytes[end+1..end+9].try_into().ok()?);
    // A path with extra components must fall back to the full walk.
    leaf_name(&leaf.to_le_bytes())?;
    let ancestor = hint.ancestor.as_ref()?.upgrade()?;
    if !ancestor.stable_children() || ancestor.is_negative()
        || ancestor.dentry_inner().has_mount.load(Ordering::Acquire) { return None; }
    // SAFETY: only ASCII bytes were accepted.
    let name = unsafe { core::str::from_utf8_unchecked(part) };
    let dir = ancestor.get_child(name)?.spare_leaf()?;
    if dir.is_negative() || dir.inner.has_mount.load(Ordering::Acquire)
        || dir.inner.is_mount_root_flag.load(Ordering::Acquire) { return None; }
    let inode = dir.inode()?.downcast_arc::<TmpInode>().ok()?;
    let owner = inode.inode_inner().super_block.as_ref()?;
    if !inode.inode_type().is_dir() || !Weak::ptr_eq(owner, &hint.mount.as_ref()?.0) {
        return None;
    }
    // The old parent can be released here: both siblings are still in
    // the same live tree. The verified mount and traversal edge are shared.
    // Reuse path capacity. Rewrite the cached prefix including the slash,
    // with no post-separator bytes from the user's current leaf.
    hint.path.truncate(start);
    hint.path.push_str(name);
    hint.dir = dir;
    hint.directory = Some(inode);
    let i = end / 8;
    hint.mask = u64::MAX >> (56 - 8 * (end & 7));
    hint.shift = ((end + 1) & 7) as u32 * 8;
    // A previous path of 56 bytes or more has no packed prefix at
    // all. Rebuild all complete words when switching to a shorter
    // sibling. Otherwise zeros in that prefix could match an empty name.
    for j in 0..i { hint.words[j] = u64::from_le(words[j]); }
    hint.words[i] = u64::from_le(words[i]) & hint.mask;
    Some(leaf)
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn current_leaf(hint: &mut ParentHint, words: &[u64; 8]) -> Option<u64> {
    hint.leaf(words).or_else(|| sibling_leaf(hint, words))
}

/// Remove a resident regular tmpfs file with a single directory hash lookup.
/// Caller holds MOUNT_TOPOLOGY. No sleeping operations, bind traversal or
/// notifications here. Keep the inode attached for surviving open handles.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn unlink_resident(path: &str) -> Option<Result<isize, SysError>> {
    let (prefix, name) = crate::utils::split_parent(path)?;
    if !prefix.starts_with('/') || prefix.len() > 128 || name.is_empty()
        || name == "." || name == ".." {
        return None;
    }
    // resident_parent only caches fully resolved, dot-free directory walks.
    let parent = resident_parent(prefix)?;
    let mut state = RESIDENT.lock();
    let ResidentState { hint, spares } = &mut *state;
    let slot = parent.dentry_inner().children.lock();
    unlink_child(slot, Component::Name(name), ChildMap::number(name),
        hint.as_ref().and_then(|h| h.mount.as_ref()), spares)
        .map(|result| result.map(|()| 0))
}

// Match the complete parent once for both indexed and named children.
// Bound the component to this snapshot, including its terminator.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn unlink_short(words: &[u64; 8]) -> Option<Result<(), SysError>> {
    unlink_window(words)
}

// Only the UP resident trap vector calls this function. Like resident
// create it cannot sleep, enable IRQs, or invoke a topology writer.
// Check that exclusion before even resolving the directory. A miss
// leaves both the directory and the pool intact.
// This variant does not allocate, grow the pool or detach shared files.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn unlink_private(words: &[u64; 8], admitted: &mut usize) -> bool {
    use hal::instruction::{Instruction, InstructionHal};
    if unsafe { Instruction::is_interrupt_enabled() } { return false; }
    // The private case cannot fall through to an allocating detach.
    // Keep shared and named paths out of its register set.
    let mut state = RESIDENT.lock();
    let ResidentState { hint, spares } = &mut *state;
    let Some(hint) = hint.as_mut() else { return false; };
    let Some(leaf) = current_leaf(hint, words) else { return false; };
    let entry = &hint.dir.inner;
    let parent = Arc::as_ptr(&hint.dir) as usize;
    let Some((owner, flags)) = hint.mount.as_ref() else { return false; };
    if *admitted != parent {
        if entry.state.load(Ordering::Acquire) == DentryState::NEGATIVE as u8
            || flags.load(Ordering::Acquire) & super::fstype::MountFlags::MS_RDONLY.bits() != 0
            || super::bind::has_bindings() { return false; }
        // Only a full trap can mutate mount state or replace this
        // directory. The return path clears admission on every such trap.
        *admitted = parent;
    }
    let mut slot = entry.children.lock();
    let Some(index) = window_index(leaf) else {
        return recycle_named(&mut slot, leaf, hint.mount.as_ref(), spares).is_some();
    };
    let Some(map) = slot.as_deref_mut() else { return false; };
    let Some(place) = map.numbered.get_mut(index) else { return false; };
    let Some(child) = place.as_mut() else { return false; };
    let n = spares.len;
    if n >= spares.limit { return false; }
    let Some(spare) = spares.slots.get_mut(n) else { return false; };
    debug_assert!(spare.is_none() && map.used > 0);
    // SAFETY: the UP entry checked IRQ state above. No intervening
    // operation can schedule or re-enable interrupts.
    let Some(run) = (unsafe { retire_private(child, owner) }) else { return false; };
    // Both slots are reserved. Publish only an empty leaf. The detached
    // tracker owns the entire extent until the directory commit finishes.
    *spare = place.take().map(core::mem::ManuallyDrop::new);
    spares.len = n + 1;
    map.used -= 1;
    // Consume both variants before the cold trim. Passing the option
    // by value avoids a conditional drop of a moved tracker on return.
    let last = map.used == 0;
    release_leaf_pages(run);
    if last { trim_empty(&mut slot); }
    true
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn release_leaf_pages(run: Option<crate::mm::FrameTracker>) {
    match run {
        Some(pages) => crate::mm::allocator::release_private(pages),
        None => (),
    }
}

// Safety: IRQs must stay disabled on UP until both unique borrows end.
// All fallible checks precede retirement, including verification of both
// owners. The extent goes back directly through its original allocator.
#[cfg(not(feature = "smp"))]
#[inline(always)]
unsafe fn retire_private(child: &mut Arc<TmpDentry>, owner: &Weak<dyn SuperBlock>)
    -> Option<Option<crate::mm::FrameTracker>>
{
    // SAFETY: masked UP, no scheduling or callbacks. Both strong and
    // weak counts must still pass on every child, observed or not.
    let entry = &mut unsafe { exclusive_masked(child)? }.inner;
    let unobserved = *entry.unobserved.get_mut();
    if !unobserved && (!local_unmounted(entry)
        || entry.children.0.get_mut().is_some()
        || matches!(entry.location.get_mut().0, EntryName(NameStorage::Shared(_))))
    { return None; }
    debug_assert!(local_unmounted(entry) && entry.children.0.get_mut().is_none()
        && !matches!(entry.location.get_mut().0, EntryName(NameStorage::Shared(_))));
    let inode = entry.inode.get_mut().local()?;
    let tmp = unsafe { exclusive_masked(inode)? };
    if !Weak::ptr_eq(tmp.inode_inner().super_block.as_ref()?, owner) { return None; }
    if !unobserved && (tmp.inode_type() != InodeMode::FILE || tmp.is_unlinkable().is_err()) {
        return None;
    }
    debug_assert!(tmp.inode_type() == InodeMode::FILE && tmp.is_unlinkable().is_ok());
    let run = tmp.take_last_link()?;
    *entry.state.get_mut() = DentryState::NEGATIVE as u8;
    Some(run)
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn unlink_window(words: &[u64; 8]) -> Option<Result<(), SysError>> {
    let mut state = RESIDENT.lock();
    let ResidentState { hint, spares } = &mut *state;
    let hint = hint.as_ref()?;
    let leaf = hint.leaf(words)?;
    let entry = &hint.dir.inner;
    if entry.state.load(Ordering::Acquire) == DentryState::NEGATIVE as u8 { return None; }
    let mut slot = entry.children.lock();
    if let Some(i) = window_index(leaf) {
        if recycle_indexed(&mut slot, i, hint.mount.as_ref(), spares).is_some() {
            return Some(Ok(()));
        }
    }
    unlink_other(slot, leaf, hint.mount.as_ref(), spares)
}

// Only a non-private or non-indexed child needs an addressable byte
// slice. Until then keep the verified name in a machine word.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn unlink_other(slot: impl core::ops::DerefMut<Target = Option<Box<ChildMap>>>,
    leaf: u64, mount: Option<&HintMount>,
    spares: &mut FreeLeaves) -> Option<Result<(), SysError>> {
    unlink_child(slot, Component::Window(&leaf.to_le_bytes()), window_index(leaf), mount, spares)
}

// Short inline names can take the same private retirement path as
// indexed names. Capacity and the live entry are checked before any
// link count or map change. Do not compact a large map on this path.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn recycle_named(slot: &mut Option<Box<ChildMap>>, leaf: u64,
    mount: Option<&HintMount>, pool: &mut FreeLeaves) -> Option<()> {
    use hashbrown::hash_map::RawEntryMut;
    let bytes = leaf.to_le_bytes();
    let name = leaf_name(&bytes)?;
    let (own, flags) = mount?;
    if flags.load(Ordering::Acquire) & super::fstype::MountFlags::MS_RDONLY.bits() != 0
        || super::bind::has_bindings() { return None; }
    let map = slot.as_mut()?;
    if map.names.len() == 1 && map.used == 0
        && (map.names.capacity() > 128 || map.numbered.len() >= 128)
    { return None; }
    let hash = name_hash(name.as_bytes());
    let RawEntryMut::Occupied(mut found) = map.names.raw_entry_mut()
        .from_hash(hash, |key| key.matches_name(name)) else { return None; };
    let child = exclusive_leaf::<_, false>(found.get_mut())?.owned_tmp_entry()?;
    let (dest, next, run) = retire_to_slot(child, own, pool)?;
    // Only TmpDentry exposes owned_tmp_entry. The existing strong
    // reference becomes the pool's owner without an intervening drop.
    *dest = Some(core::mem::ManuallyDrop::new(found.remove().spare_leaf().unwrap()));
    pool.len = next;
    release_leaf_pages(run);
    Some(())
}

// Arc::get_mut normally locks the weak count against a concurrent
// downgrade. The UP resident vector already excludes both other CPUs
// and interrupted users of the Arc. Keep both count checks, but use
// two loads rather than writing the refcount cache line twice.
// The ordinary entry and any interruptible use keep the standard check.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn exclusive_leaf<T: ?Sized, const ORDINARY: bool>(arc: &mut Arc<T>) -> Option<&mut T> {
    use hal::instruction::{Instruction, InstructionHal};
    if ORDINARY || unsafe { Instruction::is_interrupt_enabled() } {
        return Arc::get_mut(arc);
    }
    // SAFETY: this code is only compiled for UP and checked IRQ state.
    unsafe { exclusive_masked(arc) }
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
unsafe fn exclusive_masked<T: ?Sized>(arc: &mut Arc<T>) -> Option<&mut T> {
    if Arc::strong_count(arc) != 1 || Arc::weak_count(arc) != 0 { return None; }
    core::sync::atomic::compiler_fence(Ordering::Acquire);
    // SAFETY: one CPU, IRQs disabled, no suspension between the two
    // checks and the borrow. No other owner exists that could produce
    // a reference once the sole Arc is mutably borrowed.
    Some(unsafe { Arc::get_mut_unchecked(arc) })
}

// Move a private leaf directly from its directory to a free pool
// slot. Fall through without changing anything for shared objects and
// pool growth. Only after removing the final item may the map be recycled.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn recycle_indexed(slot: &mut Option<Box<ChildMap>>, index: usize, mount: Option<&HintMount>,
    pool: &mut FreeLeaves) -> Option<()>
{
    // Validate immutable admission conditions before borrowing the child.
    // The caller keeps the mount topology stable across this operation.
    let (own, flags) = mount?;
    if flags.load(Ordering::Acquire) & super::fstype::MountFlags::MS_RDONLY.bits() != 0
        || super::bind::has_bindings() {
        return None;
    }
    let children = slot.as_deref_mut()?;
    if children.used == 0 { return None; }
    let place = children.numbered.get_mut(index)?;
    ChildMap::expose(place.as_ref()?);
    let child = Arc::get_mut(place.as_mut()?)?;
    let (spare, next, run) = retire_to_slot(&mut child.inner, own, pool)?;
    let left = children.used - 1;
    children.used = left;
    *spare = place.take().map(core::mem::ManuallyDrop::new);
    pool.len = next;
    if left == 0 { trim_empty(slot); }
    // No map, child, inode, or spare pointer needs to survive the
    // allocator's overflow path. Return all physical pages immediately.
    release_leaf_pages(run);
    Some(())
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn retire_to_slot<'a>(entry: &mut DentryInner, own: &Weak<dyn SuperBlock>, pool: &'a mut FreeLeaves)
    -> Option<(&'a mut Option<core::mem::ManuallyDrop<Arc<TmpDentry>>>, usize,
        Option<crate::mm::FrameTracker>)>
{
    if !local_unmounted(entry) || entry.children.0.get_mut().is_some()
        || matches!(entry.location.get_mut().0, EntryName(NameStorage::Shared(_))) {
        return None;
    }
    let inode = entry.inode.get_mut().local()?;
    let tmp = Arc::get_mut(inode)?;
    if !Weak::ptr_eq(tmp.inode_inner().super_block.as_ref()?, own)
        || tmp.inode_type() != InodeMode::FILE || tmp.is_unlinkable().is_err() {
        return None;
    }
    // Reserve a destination before modifying the last link.
    let n = pool.len;
    if n >= pool.limit { return None; }
    let spare = pool.slots.get_mut(n)?;
    if spare.is_some() { return None; }
    // No more fallbacks after retiring the final link. The directory
    // and spare stack remain locked until the ownership transfer ends.
    let run = tmp.take_last_link()?;
    *entry.state.get_mut() = DentryState::NEGATIVE as u8;
    Some((spare, n + 1, run))
}

#[cfg(not(feature = "smp"))]
#[derive(Clone, Copy)]
pub(crate) struct Number(usize);

#[cfg(not(feature = "smp"))]
pub(crate) enum Component<'a> {
    Name(&'a str),
    Window(&'a [u8; 8]),
}

// Canonical decimals only. Test the terminator as part of the
// packed comparison. Bytes after the terminator are irrelevant.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn window_index(word: u64) -> Option<usize> {
    // Page-aligned bias fits a single RV64 immediate. Include the
    // NUL in the index. A one-digit component has NUL in byte two,
    // and a longer name has a nonzero third byte, so both miss.
    const PAIRS: [u8; 0x93a] = {
        let mut slots = [0; 0x93a];
        let mut n = 10;
        while n < 100 {
            slots[(n % 10) * 256 + b'0' as usize + n / 10] = n as u8;
            n += 1;
        }
        slots
    };
    let delta = ((word as usize) & 0xff_ffff).wrapping_sub(0x3000);
    if let Some(&i) = PAIRS.get(delta) { return (i != 0).then_some(i as usize); }
    let [a, b, ..] = word.to_le_bytes();
    if b == 0 {
        let x = a.wrapping_sub(b'0') as usize;
        return (x < 10).then_some(x);
    }
    three_digit_index(word)
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn three_digit_index(word: u64) -> Option<usize> {
    let [a, b, c, d, ..] = word.to_le_bytes();
    let x = a.wrapping_sub(b'0') as usize;
    let y = b.wrapping_sub(b'0') as usize;
    let z = c.wrapping_sub(b'0') as usize;
    if d != 0 || x.wrapping_sub(1) >= 2 || y >= 10 || z >= 10 { return None; }
    let index = 100 * x + 10 * y + z;
    (index < crate::config::PAGE_SIZE / size_of::<Option<Arc<dyn Dentry>>>()).then_some(index)
}

#[cfg(not(feature = "smp"))]
impl<'a> Component<'a> {
    // Unlike unlink, creation receives an addressable byte array with
    // byte alignment. Read only through the terminator of an indexed
    // name instead of assembling all eight bytes into a machine word
    // and reconstructing the length from the numeric value.
    #[inline(always)]
    pub(crate) fn for_create(self) -> Option<(&'a str, Option<Number>)> {
        let bytes = match self {
            Self::Name(name) => return Some((name, ChildMap::number(name).map(Number))),
            Self::Window(bytes) => bytes,
        };
        let len = if bytes[1] == 0 { 1 }
            else if bytes[2] == 0 { 2 }
            else if bytes[3] == 0 { 3 }
            else { return Some((leaf_name(bytes)?, None)); };
        let digits = &bytes[..len];
        if let Some(i) = ChildMap::number_bytes(digits) {
            // SAFETY: number_bytes accepts only canonical ASCII digits.
            let name = unsafe { core::str::from_utf8_unchecked(digits) };
            return Some((name, Some(Number(i))));
        }
        Some((leaf_name(bytes)?, None))
    }

    #[inline(always)]
    fn name(self) -> Option<&'a str> {
        match self {
            Self::Name(name) => Some(name),
            Self::Window(bytes) => leaf_name(bytes),
        }
    }
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn unlink_child(mut slot: impl core::ops::DerefMut<Target = Option<Box<ChildMap>>>,
    name: Component<'_>, index: Option<usize>, mount: Option<&HintMount>,
    spares: &mut FreeLeaves) -> Option<Result<(), SysError>>
{
    let children = slot.as_deref_mut()?;
    let Some(place) = index.and_then(|i| children.numbered.get_mut(i)).filter(|slot| slot.is_some()) else {
        return unlink_named(slot, name, mount, spares);
    };
    ChildMap::expose(place.as_ref()?);
    let spare = match detach_regular(place.as_mut()?, mount)? {
        Ok(spare) => spare,
        Err(e) => return Some(Err(e)),
    };
    // Only the final removal can release the map. No need to reload
    // its box or examine its capacity for the other removals.
    let removed = place.take()?;
    let left = children.used - 1;
    children.used = left;
    if left == 0 { trim_empty(&mut slot); }
    drop(slot);
    if spare { store_spare(spares, removed); }
    Some(Ok(()))
}

#[cfg(not(feature = "smp"))]
#[cold]
#[inline(never)]
fn trim_empty(slot: &mut Option<Box<ChildMap>>) {
    let Some(map) = slot.as_deref() else { return; };
    if map.used != 0 || !map.names.is_empty() { return; }
    let len = map.numbered.len();
    // Never transfer a named table or a partially occupied array.
    // used is updated under the same lock as all slot mutations.
    if map.names.capacity() == 0 && (64..=256).contains(&len)
        && len.is_power_of_two() && map.numbered.capacity() == len
        && crate::mm::allocator::heap_allocator::metadata_headroom()
    {
        debug_assert!(map.numbered.iter().all(Option::is_none));
        let mut pool = EMPTY_INDICES.lock();
        let stack = &mut pool[len.trailing_zeros() as usize - 6];
        if stack.len < stack.maps.len() {
            stack.maps[stack.len] = slot.take();
            stack.len += 1;
            return;
        }
    }
    if map.large_and_empty() {
        let map = slot.as_deref_mut().unwrap();
        debug_assert!(map.numbered.iter().all(Option::is_none));
        // used == 0 under the children lock. No live Arc needs to be
        // dropped. Release the backing vector without a second scan.
        unsafe { map.numbered.set_len(0); }
        *slot = None;
    }
}

// A rename or hard link can put a canonical decimal name in the general
// table. An empty numeric slot must still check that table. Keep hash
// lookup and all slow drops off the direct-slot path.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn unlink_named(mut slot: impl core::ops::DerefMut<Target = Option<Box<ChildMap>>>,
    name: Component<'_>, mount: Option<&HintMount>, spares: &mut FreeLeaves) -> Option<Result<(), SysError>>
{
    let children = slot.as_mut()?;
    let (removed, spare) = match detach_named(&mut children.names, name.name()?, mount)? {
        Ok(result) => result,
        Err(e) => return Some(Err(e)),
    };
    if children.large_and_empty() { *slot = None; }
    drop(slot);
    if spare {
        if let Some(mut child) = removed.spare_leaf() {
            // Revalidate after the virtual conversion before entering
            // the private pool. Keep externally observed objects intact.
            if Arc::get_mut(&mut child)
                .and_then(|d| d.inner.inode.get_mut().local())
                .and_then(|i| Arc::get_mut(i)).is_some() {
                store_spare(spares, child);
            }
        }
    }
    Some(Ok(()))
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn detach_named(names: &mut NameMap, name: &str, mount: Option<&HintMount>) -> Option<Result<(Arc<dyn Dentry>, bool), SysError>> {
    use hashbrown::hash_map::RawEntryMut;
    let hash = name_hash(name.as_bytes());
    let RawEntryMut::Occupied(mut entry) = names.raw_entry_mut()
        .from_hash(hash, |key| key.matches_name(name)) else { return None; };
    let child = entry.get_mut();
    let result = if let Some(owned) = Arc::get_mut(child).and_then(|d| d.owned_tmp_entry()) {
        detach_unique(owned, mount)?
    } else {
        detach_shared(child.as_ref())?
    };
    Some(result.map(|spare| (entry.remove(), spare)))
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn may_detach(entry: &DentryInner) -> bool {
    entry.state.load(Ordering::Acquire) != DentryState::NEGATIVE as u8
        && !entry.has_mount.load(Ordering::Acquire)
        && !entry.is_mount_root_flag.load(Ordering::Acquire)
        && !super::bind::has_bindings()
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn check_leaf_mount(tmp: &crate::fs::tmpfs::inode::TmpInode, hint: Option<&HintMount>) -> Result<(), SysError> {
    if let Some(own) = tmp.inode_inner().super_block.as_ref() {
        if let Some((mount, flags)) = hint {
            if Weak::ptr_eq(own, mount) {
                return if flags.load(Ordering::Acquire) & super::fstype::MountFlags::MS_RDONLY.bits() == 0 {
                    Ok(())
                } else { Err(SysError::EROFS) };
            }
        }
    }
    tmp.check_write_mount()
}

// A sole owner can unlink and release an ordinary file in one visit.
// Both get_mut calls reject weak observers. When either fails, preserve
// the complete original inode for existing links, opens and mappings.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn detach_regular(child: &mut Arc<TmpDentry>, mount: Option<&HintMount>) -> Option<Result<bool, SysError>> {
    if let Some(owned) = Arc::get_mut(child) {
        return detach_unique(&mut owned.inner, mount);
    }
    detach_shared(child.as_ref())
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn local_unmounted(entry: &mut DentryInner) -> bool {
    *entry.state.get_mut() != DentryState::NEGATIVE as u8
        && !*entry.has_mount.get_mut() && !*entry.is_mount_root_flag.get_mut()
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn detach_unique(entry: &mut DentryInner, mount: Option<&HintMount>) -> Option<Result<bool, SysError>> {
    if !local_unmounted(entry) || super::bind::has_bindings() { return None; }
    let link = entry.inode.get_mut();
    if let InodeLink::Other(i) = link {
        return detach_shared_inode(i.as_ref(), &entry.state);
    }
    let inode = link.local()?;
    let Some(tmp) = Arc::get_mut(inode) else {
        return detach_shared_inode(inode.as_ref(), &entry.state);
    };
    if tmp.inode_type() != InodeMode::FILE { return None; }
    if let Err(e) = check_leaf_mount(tmp, mount).and_then(|()| tmp.is_unlinkable()) {
        return Some(Err(e));
    }
    *entry.state.get_mut() = DentryState::NEGATIVE as u8;
    if tmp.detach_link() && entry.children.0.get_mut().is_none() && tmp.retire_leaf() {
        let key = &mut entry.location.get_mut().0;
        if matches!(key.0, NameStorage::Shared(_)) { *key = EntryName::from(""); }
        return Some(Ok(true));
    }
    Some(Ok(false))
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn detach_shared(child: &dyn Dentry) -> Option<Result<bool, SysError>> {
    let entry = child.dentry_inner();
    if !may_detach(entry) { return None; }
    let inode = entry.inode.lock();
    detach_shared_inode(inode.as_deref()?, &entry.state)
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn detach_shared_inode(inode: &dyn Inode, state: &AtomicU8) -> Option<Result<bool, SysError>> {
    let tmp = inode.as_tmp()?;
    if tmp.inode_type() != InodeMode::FILE { return None; }
    if let Err(err) = tmp.check_write_mount().and_then(|()| tmp.is_unlinkable()) {
        return Some(Err(err));
    }
    let inner = tmp.inode_inner();
    inner.set_nlink(inner.nlink().saturating_sub(1));
    state.store(DentryState::NEGATIVE as u8, Ordering::Release);
    Some(Ok(false))
}

/// helper function: Search from root using absolute path,
/// return the target dentry: maybe negative
/// first lookup in the dcache
/// if not found, search from root
pub fn global_find_dentry(path: &str) -> Result<Arc<dyn Dentry>, SysError> {
    log::debug!("global find dentry: {}", path);
    #[cfg(not(feature = "smp"))]
    if let Some((prefix, name)) = crate::utils::split_parent(path) {
        if prefix.starts_with('/') && prefix.len() <= 128 && !name.is_empty()
            && name != "." && name != ".." {
            if let Some(dir) = resident_parent(prefix) {
                return match dir.get_child(name) {
                    Some(child) => Ok(child.mounted_view()),
                    None => dir.new_neg_dentry(name),
                };
            }
        }
    }
    // get the root dentry
    let root_dentry = {
        let dcache = DCACHE.lock();
        Arc::clone(dcache.get("/").unwrap())
    };
    root_dentry.walk(path)
}

/// helper function: try to update DCACHE when create new inode
pub fn global_update_dentry(path: &str, inode: Arc<dyn Inode>) -> Result<(), SysError> {
    let cache = DCACHE.lock();
    if let Some(dentry) = cache.get(path) {
        dentry.set_inode(inode);
    }
    return Ok(())
}

/// Remove the cached name while preserving references held by open files.
pub fn global_uncache_dentry(dentry: &Arc<dyn Dentry>) {
    let path = dentry.path();
    let mut cache = DCACHE.lock();
    if cache.get(&path).is_some_and(|cached| Arc::ptr_eq(cached, dentry)) {
        cache.remove(&path);
    }
}

pub fn global_update_path(path: &str, dentry: Arc<dyn Dentry>) {
    let mut cache = DCACHE.lock();
    cache.insert(path.to_string(), dentry);
}

impl<T: Send + Sync + 'static> Dentry for MaybeUninit<T> {
    fn dentry_inner(&self) -> &DentryInner {
        todo!()
    }

    fn new(
        &self,
        _name: &str,
        _parent: Option<Arc<dyn Dentry>>,
    ) -> Arc<dyn Dentry> {
        todo!()
    }
}
