//! Bind mounts project an existing directory tree at a different path.
use alloc::{boxed::Box, collections::BTreeMap, string::{String, ToString}, sync::{Arc, Weak}, vec::Vec};
use async_trait::async_trait;

use crate::{fs::OpenFlags, sync::mutex::SpinNoIrqLock, syscall::{SysError, SysResult}};

use super::{Dentry, DentryInner, DentryState, File, FileInner, Inode, SuperBlock};
use super::file::PollEvents;

struct Binding {
    cover: Arc<dyn Dentry>,
    root: Arc<dyn Dentry>,
    // The source may itself be a mounted tmpfs.
    _source_fs: Arc<dyn SuperBlock>,
}

use core::sync::atomic::{AtomicBool, Ordering};

// Publish membership changes under the registry lock. A move keeps it nonempty.
static HAS_BINDINGS: AtomicBool = AtomicBool::new(false);
static BINDINGS: SpinNoIrqLock<BTreeMap<usize, Binding>> = SpinNoIrqLock::new(BTreeMap::new());

#[cfg(not(feature = "smp"))]
#[inline]
pub(super) fn has_bindings() -> bool {
    HAS_BINDINGS.load(Ordering::Acquire)
}

fn key(dentry: &dyn Dentry) -> usize {
    dentry as *const dyn Dentry as *const () as usize
}

pub fn mounted_at(cover: &dyn Dentry) -> Option<Arc<dyn Dentry>> {
    if !HAS_BINDINGS.load(Ordering::Acquire) { return None; }
    BINDINGS.lock().get(&key(cover)).map(|m| m.root.clone())
}

pub fn cover_of(root: &dyn Dentry) -> Option<Arc<dyn Dentry>> {
    if !HAS_BINDINGS.load(Ordering::Acquire) { return None; }
    let mounts = BINDINGS.lock();
    mounts.values().find(|m| key(m.root.as_ref()) == key(root)).map(|m| m.cover.clone())
}

pub fn snapshot() -> Vec<Arc<dyn Dentry>> {
    BINDINGS.lock().values().map(|m| m.root.clone()).collect()
}

pub fn attach(source: Arc<dyn Dentry>, cover: Arc<dyn Dentry>) -> SysResult {
    let source_inode = source.inode().ok_or(SysError::ENOENT)?;
    let target_inode = cover.inode().ok_or(SysError::ENOENT)?;
    if source.is_negative() || cover.is_negative() {
        return Err(SysError::ENOENT);
    }
    if source_inode.inode_type().is_dir() != target_inode.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    if cover.parent().is_none() || cover.is_mount_root() {
        return Err(SysError::EBUSY);
    }
    let source_fs = source_inode.inode_inner().super_block.as_ref()
        .and_then(Weak::upgrade).ok_or(SysError::EOPNOTSUPP)?;
    let backing = source.bind_backing().unwrap_or(source);
    let root = Alias::new(backing, &cover.name(), cover.parent());
    let mut mounts = BINDINGS.lock();
    mounts.insert(key(cover.as_ref()), Binding { cover, root, _source_fs: source_fs });
    super::dentry::invalidate_parent();
    HAS_BINDINGS.store(true, Ordering::Release);
    Ok(0)
}

pub fn move_mount(root: &Arc<dyn Dentry>, old_cover: &dyn Dentry, cover: Arc<dyn Dentry>) -> SysResult {
    let parent = cover.parent().ok_or(SysError::EINVAL)?;
    let mut mounts = BINDINGS.lock();
    let mut mount = mounts.remove(&key(old_cover)).ok_or(SysError::EINVAL)?;
    root.relocate(&parent, cover.name());
    mount.cover = cover;
    mounts.insert(key(mount.cover.as_ref()), mount);
    Ok(0)
}

pub fn detach(root: &Arc<dyn Dentry>, cover: &dyn Dentry) -> SysResult {
    // The registry and the syscall lookup each hold one root reference.
    if Arc::strong_count(root) > 2 || root.mount_tree_busy() {
        return Err(SysError::EBUSY);
    }
    let mut mounts = BINDINGS.lock();
    mounts.remove(&key(cover));
    HAS_BINDINGS.store(!mounts.is_empty(), Ordering::Release);
    Ok(0)
}

struct Alias {
    inner: DentryInner,
    backing: Arc<dyn Dentry>,
    this: Weak<Alias>,
}

impl Alias {
    fn new(backing: Arc<dyn Dentry>, name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        Arc::new_cyclic(|this| Self {
            inner: DentryInner::new(name, parent),
            backing,
            this: this.clone(),
        })
    }

    fn child_view(&self, source: Arc<dyn Dentry>) -> Option<Arc<dyn Dentry>> {
        let parent: Arc<dyn Dentry> = self.this.upgrade()?;
        let mut slot = self.inner.children.lock();
        let children = slot.get_or_insert_with(Default::default);
        let name = source.name_key();
        if let Some(cached) = children.get(&name) {
            if cached.bind_backing().is_some_and(|backing| Arc::ptr_eq(&backing, &source)) {
                return Some(cached.clone());
            }
        }
        let child = Self::new(source, &name, Some(parent));
        children.insert(name, child.clone());
        Some(child)
    }
}

impl Dentry for Alias {
    fn dentry_inner(&self) -> &DentryInner { &self.inner }

    fn bind_backing(&self) -> Option<Arc<dyn Dentry>> { Some(self.backing.clone()) }

    fn inode(&self) -> Option<Arc<dyn Inode>> { self.backing.inode() }
    fn set_inode(&self, inode: Arc<dyn Inode>) { self.backing.set_inode(inode); }
    fn clear_inode(&self) { self.backing.clear_inode(); }
    fn state(&self) -> DentryState { self.backing.state() }
    fn set_state(&self, state: DentryState) { self.backing.set_state(state); }
    fn is_negative(&self) -> bool { self.backing.is_negative() }

    fn new(&self, name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        let backing_parent = parent.as_ref().map(|p| p.bind_backing().unwrap_or_else(|| p.clone()));
        let child = self.backing.new(name, backing_parent);
        Self::new(child, name, parent)
    }

    fn get_child(&self, name: &str) -> Option<Arc<dyn Dentry>> {
        match self.backing.get_child(name) {
            Some(source) => self.child_view(source),
            None => {
                if let Some(map) = self.inner.children.lock().as_mut() { map.remove(name); }
                None
            }
        }
    }

    fn children(&self) -> BTreeMap<String, Arc<dyn Dentry>> {
        self.backing.children().into_iter()
            .filter_map(|(name, child)| self.child_view(child).map(|child| (name, child)))
            .collect()
    }

    fn add_child(&self, child: Arc<dyn Dentry>) {
        if let Some(backing) = child.bind_backing() {
            self.backing.add_child(backing);
        } else {
            self.backing.add_child(child.clone());
        }
        let key = child.name_key();
        self.inner.children.lock().get_or_insert_with(Default::default).insert(key, child);
    }

    fn remove_child(&self, name: &str) {
        self.backing.remove_child(name);
        if let Some(map) = self.inner.children.lock().as_mut() { map.remove(name); }
    }

    fn lookup_uncached_child(self: Arc<Self>, name: &str) -> Option<Arc<dyn Dentry>> {
        let backing = self.backing.clone().lookup_uncached_child(name)?;
        let parent: Arc<dyn Dentry> = self;
        Some(Self::new(backing, name, Some(parent)))
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        Ok(self.backing.clone().load_child_dentry()?.into_iter()
            .filter_map(|child| self.child_view(child)).collect())
    }

    fn new_neg_dentry(self: Arc<Self>, name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let child = self.backing.clone().new_neg_dentry(name)?;
        let parent: Arc<dyn Dentry> = self;
        Ok(Self::new(child, name, Some(parent)))
    }

    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        let file = self.backing.clone().open(flags)?;
        Some(Arc::new(AliasFile { file, path: self }))
    }
}

struct AliasFile {
    file: Arc<dyn File>,
    path: Arc<dyn Dentry>,
}

#[async_trait]
impl File for AliasFile {
    fn file_inner(&self) -> &FileInner { self.file.file_inner() }
    fn dentry(&self) -> Option<Arc<dyn Dentry>> { Some(self.path.clone()) }
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> { self.file.inode() }
    fn readable(&self) -> bool { self.file.readable() }
    fn writable(&self) -> bool { self.file.writable() }
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> { self.file.read(buf).await }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> { self.file.write(buf).await }
    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.file.read_at(offset, buf).await
    }
    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.file.write_at(offset, buf).await
    }
    fn ioctl(&self, cmd: usize, arg: usize) -> SysResult { self.file.ioctl(cmd, arg) }
    async fn base_poll(&self, events: PollEvents) -> PollEvents { self.file.base_poll(events).await }
}
