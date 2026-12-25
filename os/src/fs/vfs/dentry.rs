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
use crate::fs::tmpfs::dentry::TmpDentry;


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
    Inline(u8, [u8; 7]),
    Shared(Arc<str>),
}

const _: () = assert!(size_of::<EntryName>() == size_of::<Arc<str>>());

impl EntryName {
    /// A raw bucket match still requires exact byte equality. Compare
    /// short names in place without a call to a variable-length memcmp.
    #[inline]
    pub(crate) fn matches_name(&self, name: &str) -> bool {
        if let NameStorage::Inline(len, bytes) = &self.0 {
            if *len as usize != name.len() { return false; }
            match name.as_bytes() {
                [a] => return bytes[0] == *a,
                [a, b] => return bytes[0] == *a && bytes[1] == *b,
                [a, b, c] => return bytes[0] == *a && bytes[1] == *b && bytes[2] == *c,
                [a, b, c, d] => return bytes[..4] == [*a, *b, *c, *d],
                [a, b, c, d, e] => return bytes[..5] == [*a, *b, *c, *d, *e],
                [a, b, c, d, e, f] => return bytes[..6] == [*a, *b, *c, *d, *e, *f],
                [a, b, c, d, e, f, g] => return *bytes == [*a, *b, *c, *d, *e, *f, *g],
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
            Self(NameStorage::Inline(len as u8, bytes))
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
            // Only From<&str> constructs this variant. The entire input
            // fits in bytes, so the prefix never splits a UTF-8 sequence.
            NameStorage::Inline(len, bytes) => unsafe {
                core::str::from_utf8_unchecked(&bytes[..*len as usize])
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
        let len = (i + 1).next_power_of_two().max(if i < 8 { 8 } else { 64 });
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
                if let Some(old) = slot.replace(tmp) { return Some(old); }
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
        let busy = map.numbered.iter().flatten().any(|child| test(child.as_ref(), Arc::strong_count(child)));
        busy
    }
}

/// basic dentry object
pub struct DentryInner {
    /// Name and parent change together when a tmpfs entry is renamed.
    location: SpinLock<(EntryName, Option<Weak<dyn Dentry>>)>,
    /// inode it points to
    pub inode: SpinLock<Option<Arc<dyn Inode>>>,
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
    /// A filesystem covering this directory during pathname traversal.
    pub mounted: SpinLock<Option<Arc<dyn SuperBlock>>>,
}

impl DentryInner {
    /// create a unused dentry: no children in it
    pub fn new(
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
    ) -> Self {
        let inode = SpinLock::new(None);
        Self {
            location: SpinLock::new((EntryName::from(name), parent.map(|p| Arc::downgrade(&p)))),
            inode,
            children: Children::new(),
            state: AtomicU8::new(DentryState::UNUSED as u8),
            has_mount: AtomicBool::new(false),
            is_mount_root_flag: AtomicBool::new(false),
            mounted: SpinLock::new(None),
        }
    }

    /// Build a positive entry privately. The directory lock publishes
    /// name, parent, state and inode together with the hash table insertion.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn positive(name: EntryName, parent: &Arc<dyn Dentry>, inode: Arc<dyn Inode>) -> Self {
        Self {
            location: SpinLock::new((name, Some(Arc::downgrade(parent)))),
            inode: SpinLock::new(Some(inode)),
            children: Children::new(),
            state: AtomicU8::new(DentryState::USED as u8),
            has_mount: AtomicBool::new(false),
            is_mount_root_flag: AtomicBool::new(false),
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
       self.dentry_inner().inode.lock().as_ref().map(Arc::clone)
    }
    /// set the inode it points to
    fn set_inode(&self, inode: Arc<dyn Inode>) {
        log::debug!("dentry: {} set inode", self.path());
        {
            let mut slot = self.dentry_inner().inode.lock();
            if slot.is_some() {
                warn!("[Dentry] trying to replace inode with {:?}", self.name());
            }
            *slot = Some(inode);
        }
        self.dentry_inner().state.store(DentryState::USED as u8, Ordering::Release);
    }
    /// clear the inode, now it doesnt have a inode
    fn clear_inode(&self) {
        log::debug!("dentry: {} clear inode", self.path());
        *self.dentry_inner().inode.lock() = None;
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
            if let Some(child) = entry { result.insert(i.to_string(), child.clone()); }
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
        children.remove(name);
        if children.large_and_empty() {
            *slot = None;
        }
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
        self.dentry_inner().children.any(|child, owners| {
            owners > 1
                || child.dentry_inner().mounted.lock().is_some()
                || super::bind::mounted_at(child).is_some()
                || child.mount_tree_busy()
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


// One weak hint for consecutive absolute lookups in the same directory.
// Never hold a mount busy. Single-core directory walks do not suspend.
#[cfg(not(feature = "smp"))]
type HintMount = (Weak<dyn SuperBlock>, Arc<core::sync::atomic::AtomicU32>);

#[cfg(not(feature = "smp"))]
struct ParentHint {
    path: String,
    dir: Weak<TmpDentry>,
    // A weak identity and the same atomic word used by remount. Neither
    // pins the mount. A moved or foreign inode must recheck its own mount.
    mount: Option<HintMount>,
    // First 56 bytes of path with the final separator, zero-padded.
    words: [u64; 7],
    mask: u64,
}

#[cfg(not(feature = "smp"))]
impl ParentHint {
    #[inline(never)]
    fn new(path: &str, dir: &Arc<TmpDentry>) -> Self {
        let n = path.len();
        let mut bytes = [0u8; 56];
        if n < bytes.len() {
            bytes[..n].copy_from_slice(path.as_bytes());
            bytes[n] = b'/';
        }
        Self {
            path: path.to_string(),
            dir: Arc::downgrade(dir),
            mount: dir.inode().and_then(|inode| {
                let weak = inode.inode_inner().super_block.as_ref()?;
                Some((weak.clone(), weak.upgrade()?.inner().shared_flags()))
            }),
            words: core::array::from_fn(|i| u64::from_le_bytes(bytes[8*i..8*i+8].try_into().unwrap())),
            mask: u64::MAX >> (56 - 8 * (n & 7)),
        }
    }

    /// Compare the resolved prefix and extract the name in one pass.
    /// The caller holds a verified, aligned 64-byte read window on UP.
    /// No reference to userspace survives the loads. The final two
    /// words overlap the separator and the name, so read each once.
    #[inline(always)]
    fn leaf(&self, words: &[u64; 8]) -> Option<[u8; 8]> {
        let n = self.path.len();
        if n >= 56 { return None; }
        let i = n >> 3;
        let diff = |j: usize| self.words[j] ^ u64::from_le(words[j]);
        let mut head = 0;
        if i >= 2 {
            head = diff(0) | diff(1);
            if i >= 4 { head |= diff(2) | diff(3); }
            if i == 6 { head |= diff(4) | diff(5); }
        }
        if i & 1 != 0 { head |= diff(i - 1); }
        let tail = u64::from_le(words[i]);
        if head | ((tail ^ self.words[i]) & self.mask) != 0 { return None; }
        let next = u64::from_le(words[i + 1]);
        let shift = ((n + 1) & 7) * 8;
        let leaf = if shift == 0 { next } else { (tail >> shift) | (next << (64 - shift)) };
        Some(leaf.to_le_bytes())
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
    { RESIDENT.lock().hint = None; }
}

// On these targets generic memcmp may visit one byte at a time. Compare
// aligned prefixes in machine words, preserving exact equality for all tails.
#[cfg(not(feature = "smp"))]
#[inline]
fn same_parent(a: &str, b: &str) -> bool {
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
        return n == a.len() || a.as_bytes()[n] == b.as_bytes()[n];
    }
    a == b
}

#[cfg(not(feature = "smp"))]
#[inline]
pub(crate) fn resident_parent(prefix: &str) -> Option<Arc<dyn Dentry>> {
    if let Some(hint) = RESIDENT.lock().hint.as_ref() {
        if same_parent(&hint.path, prefix) {
            if let Some(parent) = hint.dir.upgrade().filter(|p| !p.is_negative()) {
                return Some(parent);
            }
        }
    }
    walk_resident_parent(prefix)
}

// A cache hit needs no stack space for the directory walk or String.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn walk_resident_parent(prefix: &str) -> Option<Arc<dyn Dentry>> {
    let mut dir = DCACHE.lock().get("/")?.clone();
    for part in prefix.split('/').filter(|part| !part.is_empty()) {
        if part == "." || part == ".." || !dir.stable_children() {
            return None;
        }
        let next = dir.get_child(part)?;
        if next.is_negative() || next.dentry_inner().has_mount.load(Ordering::Acquire)
            || super::bind::mounted_at(next.as_ref()).is_some() {
            return None;
        }
        dir = next;
    }
    if !dir.children_resident() || !dir.inode()?.inode_type().is_dir() {
        return None;
    }
    // Keep only a weak, concrete directory in the hint. Other backends
    // keep their normal resolution path even if they implement resident lookup.
    let dir = dir.spare_leaf()?;
    RESIDENT.lock().hint = Some(ParentHint::new(prefix, &dir));
    Some(dir)
}

// A bounded slab of detached, empty tmpfs leaves. Capacity includes the
// two buddy blocks (128 + 256 bytes) and one thin pointer per slot. The
// heap name and data pages are released on unlink. The two weak links
// can keep their allocation headers alive, never the parent or mount.
// Both are revalidated at reuse. Cap retention at one pair per slot.
// Prove unique ownership under the directory lock. Only detached
// entries with no live data or accounting charge reach this pool.
#[cfg(not(feature = "smp"))]
const LEAF_LIMIT: usize = 8192;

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
    pool.limit = (pool.len * 2).max(64);
    true
}

#[cfg(not(feature = "smp"))]
#[inline]
pub(crate) fn reuse_leaf(key: &mut EntryName, parent: &Arc<dyn Dentry>, mount: &Arc<dyn SuperBlock>,
    mode: InodeMode, uid: u32, gid: u32) -> Option<(Arc<TmpDentry>, Arc<dyn Inode>)>
{
    let mut child = {
        let mut state = RESIDENT.lock();
        let pool = &mut state.spares;
        let n = pool.len.checked_sub(1)?;
        pool.len = n;
        core::mem::ManuallyDrop::into_inner(pool.slots[n].take()?)
    };
    // SAFETY: direct slots can enter only via detach_unique, which
    // proved both Arcs exclusive. Named slots recheck after narrowing
    // the trait object. Neither Arc is exposed while pooled.
    debug_assert!(Arc::get_mut(&mut child).is_some());
    let entry = &mut unsafe { Arc::get_mut_unchecked(&mut child) }.inner;
    let inode = entry.inode.get_mut().as_mut()?;
    debug_assert!(Arc::get_mut(inode).is_some());
    unsafe { Arc::get_mut_unchecked(inode) }.unique_tmp()?.reset_leaf(mount, mode, uid, gid);
    let (old_key, old_parent) = entry.location.get_mut();
    // Consume the new name only after every fallible step. A miss leaves
    // the caller's key intact for the allocation path.
    core::mem::swap(old_key, key);
    if !old_parent.as_ref().is_some_and(|old| core::ptr::addr_eq(old.as_ptr(), Arc::as_ptr(parent))) {
        *old_parent = Some(Arc::downgrade(parent));
    }
    *entry.state.get_mut() = DentryState::USED as u8;
    let inode = inode.clone();
    Some((child, inode))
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
    let parent = parent.dir.upgrade()?;
    drop(hint);
    if parent.is_negative() { return None; }
    Some((parent, leaf))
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
    unlink_child(parent.dentry_inner(), Component::Name(name), hint.as_ref().and_then(|h| h.mount.as_ref()), spares)
        .map(|result| result.map(|()| 0))
}

// Match the complete parent once for both indexed and named children.
// Bound the component to this snapshot, including its terminator.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn unlink_short(words: &[u64; 8]) -> Option<Result<(), SysError>> {
    let mut state = RESIDENT.lock();
    let ResidentState { hint, spares } = &mut *state;
    let hint = hint.as_ref()?;
    let leaf = hint.leaf(words)?;
    let dir = hint.dir.upgrade()?;
    let entry = &dir.inner;
    // The hint is installed only for a children_resident directory
    // without an active bind. Test its state under the topology lock.
    if entry.state.load(Ordering::Acquire) == DentryState::NEGATIVE as u8 { return None; }
    unlink_child(entry, Component::Window(&leaf), hint.mount.as_ref(), spares)
}

#[cfg(not(feature = "smp"))]
#[derive(Clone, Copy)]
pub(crate) struct Number(usize);

#[cfg(not(feature = "smp"))]
pub(crate) enum Component<'a> {
    Name(&'a str),
    Window(&'a [u8; 8]),
}

#[cfg(not(feature = "smp"))]
impl<'a> Component<'a> {
    #[inline(always)]
    fn index(&self) -> Option<usize> {
        match self {
            Self::Name(name) => ChildMap::number(name),
            Self::Window(leaf) => {
                // Validate digits directly in the snapshot without slicing.
                // Test the terminator too, so "10x", "01" and "1/2" never
                // alias an indexed entry. Unrelated bytes after NUL are ignored.
                let [a,b,c,d,..] = **leaf;
                let x = a.wrapping_sub(b'0') as usize;
                if b == 0 { return (x < 10).then_some(x); }
                let y = b.wrapping_sub(b'0') as usize;
                if c == 0 {
                    if x.wrapping_sub(1) >= 9 || y >= 10 { return None; }
                    return Some(10 * x + y);
                }
                let z = c.wrapping_sub(b'0') as usize;
                if d != 0 || x.wrapping_sub(1) >= 2 || y >= 10 || z >= 10 { return None; }
                let index = 100 * x + 10 * y + z;
                (index < crate::config::PAGE_SIZE / size_of::<Option<Arc<dyn Dentry>>>()).then_some(index)
            }
        }
    }
    // The indexed path already validated every digit, its canonical
    // spelling and the terminator. Only other names need the full scan.
    #[inline(always)]
    pub(crate) fn for_create(self) -> Option<(&'a str, Option<Number>)> {
        if let Some(i) = self.index() {
            let name = match self {
                Self::Name(name) => name,
                Self::Window(bytes) => {
                    let len = 1 + usize::from(i >= 10) + usize::from(i >= 100);
                    // SAFETY: index() only admits 1..=3 ASCII digits,
                    // excludes leading zeroes, and checks NUL at len.
                    unsafe { core::str::from_utf8_unchecked(&bytes[..len]) }
                }
            };
            return Some((name, Some(Number(i))));
        }
        Some((self.name()?, None))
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
#[inline(always)]
fn unlink_child(dir: &DentryInner, name: Component<'_>, mount: Option<&HintMount>,
    spares: &mut FreeLeaves) -> Option<Result<(), SysError>>
{
    // Do not let passing the component to the hash path force it to
    // escape to the stack before decoding its index.
    let index = name.index();
    let mut slot = dir.children.lock();
    let children = slot.as_deref_mut()?;
    let Some(place) = index.and_then(|i| children.numbered.get_mut(i)).filter(|slot| slot.is_some()) else {
        return unlink_named(slot, name, mount, spares);
    };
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
#[inline(never)]
fn trim_empty(slot: &mut Option<Box<ChildMap>>) {
    if slot.as_deref().is_some_and(ChildMap::large_and_empty) { *slot = None; }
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
                .and_then(|d| d.inner.inode.get_mut().as_mut())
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
fn detach_unique(entry: &mut DentryInner, mount: Option<&HintMount>) -> Option<Result<bool, SysError>> {
    if *entry.state.get_mut() == DentryState::NEGATIVE as u8
        || *entry.has_mount.get_mut() || *entry.is_mount_root_flag.get_mut()
        || super::bind::has_bindings() { return None; }
    let inode = entry.inode.get_mut().as_mut()?;
    let Some(inode) = Arc::get_mut(inode) else {
        return detach_shared_inode(inode.as_ref(), &entry.state);
    };
    let tmp = inode.unique_tmp()?;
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
