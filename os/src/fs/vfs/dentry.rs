//! virtual file system dentry

use core::{default, mem::MaybeUninit, sync::atomic::{AtomicBool, AtomicU8, Ordering}};

use crate::{fs::{vfs::{dentry, inode::InodeMode}, OpenFlags}, sync::mutex::SpinLock, syscall::SysError, utils::rel_path_to_abs};

use super::{superblock, File, Inode, SuperBlock};

use alloc::{
    boxed::Box, collections::btree_map::BTreeMap, format, string::{String, ToString}, sync::{Arc, Weak}, vec::Vec
};
use log::{info, warn};
use hashbrown::HashMap;


/// Non-directories and empty directories need no hash table. The enclosing
/// dentry lock serializes first insertion with lookups and removals.
#[derive(Default)]
pub(super) struct Children(Option<Box<HashMap<Arc<str>, Arc<dyn Dentry>>>>);

impl Children {
    pub(super) fn get(&self, name: &str) -> Option<&Arc<dyn Dentry>> {
        self.0.as_ref()?.get(name)
    }

    pub(super) fn insert(&mut self, name: Arc<str>, child: Arc<dyn Dentry>) {
        self.0.get_or_insert_with(Box::default).insert(name, child);
    }

    pub(super) fn remove(&mut self, name: &str) {
        if let Some(map) = self.0.as_mut() {
            map.remove(name);
            if map.is_empty() && map.capacity() > 128 {
                self.0 = None;
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = (&Arc<str>, &Arc<dyn Dentry>)> {
        self.0.iter().flat_map(|map| map.iter())
    }

    fn values(&self) -> impl Iterator<Item = &Arc<dyn Dentry>> {
        self.0.iter().flat_map(|map| map.values())
    }
}

/// basic dentry object
pub struct DentryInner {
    /// Name and parent change together when a tmpfs entry is renamed.
    location: SpinLock<(Arc<str>, Option<Weak<dyn Dentry>>)>,
    /// inode it points to
    pub inode: SpinLock<Option<Arc<dyn Inode>>>,
    /// children
    /// in the case of mount a fs under another fs
    /// we cannot get the child using inode
    /// thats why we need children field
    pub(super) children: SpinLock<Children>,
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
            location: SpinLock::new((Arc::from(name), parent.map(|p| Arc::downgrade(&p)))),
            inode,
            children: SpinLock::new(Children::default()),
            state: AtomicU8::new(DentryState::UNUSED as u8),
            has_mount: AtomicBool::new(false),
            is_mount_root_flag: AtomicBool::new(false),
            mounted: SpinLock::new(None),
        }
    }

    pub fn set_mounted(&self, sb: Option<Arc<dyn SuperBlock>>) {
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
        self.dentry_inner().children.lock().iter()
            .map(|(name, entry)| (name.to_string(), entry.clone())).collect()
    }
    /// get a child
    fn get_child(&self, name: &str) -> Option<Arc<dyn Dentry>> {
        self.dentry_inner().children.lock().get(name).cloned()
    }
    /// add a child
    fn add_child(&self, child: Arc<dyn Dentry>) {
        self.add_child_named(child.shared_name(), child);
    }
    /// The map key and child share one immutable allocation. Rename
    /// replaces the Arc, so an old key cannot change inside a hash table.
    fn add_child_named(&self, name: Arc<str>, child: Arc<dyn Dentry>) {
        self.dentry_inner().children.lock().insert(name, child);
    }
    /// remove a child
    fn remove_child(&self, name: &str) {
        self.dentry_inner().children.lock().remove(name);
    }
    /// tider way to get name
    fn name(&self) -> String {
        self.dentry_inner().location.lock().0.to_string()
    }
    fn shared_name(&self) -> Arc<str> {
        self.dentry_inner().location.lock().0.clone()
    }
    /// Resolve the parent and compare the basename under one location lock.
    fn unlink_location(&self, basename: &str) -> (Option<String>, Option<Arc<dyn Dentry>>) {
        let location = self.dentry_inner().location.lock();
        let alias = (basename.is_empty() || location.0.as_ref() != basename).then(|| location.0.to_string());
        (alias, location.1.as_ref().and_then(Weak::upgrade))
    }
    fn location(&self) -> (String, Option<Arc<dyn Dentry>>) {
        let location = self.dentry_inner().location.lock();
        (location.0.to_string(), location.1.as_ref().and_then(Weak::upgrade))
    }
    fn relocate(&self, parent: &Arc<dyn Dentry>, name: String) {
        *self.dentry_inner().location.lock() = (Arc::from(name), Some(Arc::downgrade(parent)));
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
        self.children().values().any(|child| !child.is_negative())
    }

    pub fn contains_mount(&self) -> bool {
        self.is_mount_root() || self.children_contain_mount()
    }

    fn children_contain_mount(&self) -> bool {
        self.dentry_inner().children.lock().values().any(|child| {
            child.dentry_inner().mounted.lock().is_some()
                || super::bind::mounted_at(child.as_ref()).is_some() || child.children_contain_mount()
        })
    }

    pub fn mount_tree_busy(&self) -> bool {
        self.dentry_inner().children.lock().values().any(|child| {
            Arc::strong_count(child) > 1
                || child.dentry_inner().mounted.lock().is_some()
                || super::bind::mounted_at(child.as_ref()).is_some()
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
        let dentry = current.walk(path)?;
        if dentry.state() == DentryState::NEGATIVE {
            info!("[DENTRY] invalid path! {}", dentry.path());
            Ok(None)
        } else {
            Ok(Some(dentry.clone()))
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
        for name in path.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if let Some(child) = current.get_child(name) {
                current = child.mounted_view();
                continue;
            }
            #[cfg(not(feature = "smp"))]
            if current.children_resident() {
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
                let negative = current.new_neg_dentry(name)?;
                return Ok(negative);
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


/// helper function: Search from root using absolute path,
/// return the target dentry: maybe negative
/// first lookup in the dcache
/// if not found, search from root
pub fn global_find_dentry(path: &str) -> Result<Arc<dyn Dentry>, SysError> {
    log::debug!("global find dentry: {}", path);
    // {
    //     let cache = DCACHE.lock();
    //     if let Some(dentry) = cache.get(path) {
    //         return Ok(dentry.clone());
    //     }
    // }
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
