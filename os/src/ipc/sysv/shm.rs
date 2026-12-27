// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::{collections::BTreeMap, sync::Arc};
use hal::{addr::RangePPNHal, constant::{Constant, ConstantsHal}};
use crate::{fs::page::{cache::PageCache, page::Page}, sync::mutex::SpinNoIrqLock,
    syscall::SysError, timer::get_current_time_sec};

use super::IpcPerm;

/// shared memory manager instance
pub static SHM_MANAGER: ShmManager = ShmManager::new();

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ShmIdDs {
    // Ownership and permissions
    pub perm: IpcPerm,
    // Size of segment (bytes). In our system, this must be aligned
    pub segsz: usize,
    // Last attach time
    pub atime: usize,
    // Last detach time
    pub dtime: usize,
    // Creation time/time of last modification via shmctl()
    pub ctime: usize,
    // PID of creator
    pub cpid: usize,
    // PID of last shmat(2)/shmdt(2)
    pub lpid: usize,
    // No. of current attaches
    pub nattch: usize,
}

/// Linux 64-bit shmctl(IPC_STAT) layout, shared by RV64 and LA64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShmStat {
    perm: IpcPerm,
    segsz: u64,
    atime: i64,
    dtime: i64,
    ctime: i64,
    cpid: i32,
    lpid: i32,
    nattch: u64,
    reserved: [u64; 2],
}

const _: () = assert!(core::mem::size_of::<ShmStat>() == 112);

impl ShmIdDs {
    pub fn stat(&self) -> ShmStat {
        ShmStat {
            perm: self.perm,
            segsz: self.segsz as u64,
            atime: self.atime as i64,
            dtime: self.dtime as i64,
            ctime: self.ctime as i64,
            cpid: self.cpid as i32,
            lpid: self.lpid as i32,
            nattch: self.nattch as u64,
            reserved: [0; 2],
        }
    }


    pub fn new(sz: usize, cpid: usize) -> Self {
        Self {
            perm: IpcPerm::default(),
            segsz: sz,
            atime: 0,
            dtime: 0,
            ctime: get_current_time_sec(),
            cpid: cpid,
            lpid: 0,
            nattch: 0,
        }
    }

    pub fn may_read_write(&self, uid: u32, gid: u32, access: u32) -> bool {
        let shift = if uid == self.perm.uid || uid == self.perm.cuid {
            6
        } else if gid == self.perm.gid || gid == self.perm.cgid {
            3
        } else {
            0
        };
        uid == 0 || ((self.perm.mode >> shift) & access) == access
    }

    pub fn may_control(&self, uid: u32) -> bool {
        uid == 0 || uid == self.perm.uid || uid == self.perm.cuid
    }

    pub fn set_permissions(&mut self, stat: ShmStat) {
        self.perm.uid = stat.perm.uid;
        self.perm.gid = stat.perm.gid;
        self.perm.mode = (self.perm.mode & !0o777) | (stat.perm.mode & 0o777);
        self.ctime = get_current_time_sec();
    }

    pub fn attach(&mut self, lpid: usize) {
        // shm_atime is set to the current time.
        self.atime = get_current_time_sec();
        // shm_lpid is set to the process-ID of the calling process.
        self.lpid = lpid;
        // shm_nattch is incremented by one.
        self.nattch += 1;
    }

    /// return whether the SHARED_MEMORY_MANAGER should remove the SharedMemory
    /// which self ShmIdDs belongs to;
    pub fn detach(&mut self, lpid: usize) -> bool {
        // shm_dtime is set to the current time.
        self.dtime = get_current_time_sec();
        // shm_lpid is set to the process-ID of the calling process.
        self.lpid = lpid;
        // shm_nattch is decremented by one.
        self.nattch -= 1;
        if self.nattch == 0 {
            return true;
        }
        false
    }
}

/// shared memory object
pub struct ShmObj {
    id: usize,
    pub shmid_ds: SpinNoIrqLock<ShmIdDs>,
    cache: PageCache,
}

unsafe impl Send for ShmObj {}
unsafe impl Sync for ShmObj {}

impl ShmObj {
    /// new
    fn new(id:usize, size: usize, pid: usize) -> Self {
        let ret = Self {
            id,
            shmid_ds: SpinNoIrqLock::new(ShmIdDs::new(size, pid)),
            cache: PageCache::new()
        };
        ret
    }
}

impl ShmObj {
    /// Anonymous shared mmap pages are owned by the VMAs that reference them.
    pub fn anonymous(size: usize, pid: usize) -> Arc<Self> {
        Arc::new(Self::new(0, size, pid))
    }

    /// get id
    pub fn get_id(&self) -> usize {
        self.id
    }

    /// read_page_at
    pub fn read_page_at(self: Arc<Self>, offset: usize) -> Option<Arc<Page>> {
        if offset % Constant::PAGE_SIZE != 0 || offset >= self.shmid_ds.lock().segsz {
            return None;
        }
        if let Some(page) = self.cache.get_page(offset) {
            return Some(page);
        }
        let mut pages = self.cache.get_pages().wlock();
        let page = pages.entry(offset).or_insert_with(|| {
            let page = Page::new(offset);
            page.frame().range_ppn.get_slice_mut::<usize>().fill(0);
            page
        });
        Some(page.clone())
    }
}

/// IDs and keys belong to separate namespaces. Keep lookup and creation atomic.
struct ShmTable {
    files: BTreeMap<i32, Arc<ShmObj>>,
    keys: BTreeMap<i32, i32>,
    next_id: i32,
}

pub struct ShmManager(SpinNoIrqLock<ShmTable>);

impl ShmManager {
    const fn new() -> Self {
        Self(SpinNoIrqLock::new(ShmTable {
            files: BTreeMap::new(),
            keys: BTreeMap::new(),
            next_id: 1,
        }))
    }

    pub fn get(&self, id: i32) -> Option<Arc<ShmObj>> {
        self.0.lock().files.get(&id).cloned()
    }

    pub fn get_or_create(
        &self,
        key: i32,
        size: usize,
        flags: i32,
        pid: usize,
        owner: (u32, u32),
    ) -> Result<i32, SysError> {
        const IPC_CREAT: i32 = 0o1000;
        const IPC_EXCL: i32 = 0o2000;
        let mut table = self.0.lock();
        if key != super::IPC_PRIVATE {
            if let Some(&id) = table.keys.get(&key) {
                if flags & (IPC_CREAT | IPC_EXCL) == IPC_CREAT | IPC_EXCL {
                    return Err(SysError::EEXIST);
                }
                let ds = table.files[&id].shmid_ds.lock();
                if !ds.may_read_write(owner.0, owner.1, ((flags | (flags >> 3) | (flags >> 6)) & 7) as u32) {
                    return Err(SysError::EACCES);
                }
                if ds.segsz < size {
                    return Err(SysError::EINVAL);
                }
                return Ok(id);
            }
            if flags & IPC_CREAT == 0 {
                return Err(SysError::ENOENT);
            }
        }
        if size == 0 || size.checked_add(Constant::PAGE_SIZE - 1).is_none() {
            return Err(SysError::EINVAL);
        }

        let id = table.next_id;
        table.next_id = id.checked_add(1).ok_or(SysError::ENOSPC)?;
        let segment = Arc::new(ShmObj::new(id as usize, size, pid));
        segment.shmid_ds.lock().perm = IpcPerm {
            key, uid: owner.0, gid: owner.1, cuid: owner.0, cgid: owner.1,
            mode: flags as u32 & 0o777, ..IpcPerm::default()
        };
        table.files.insert(id, segment);
        if key != super::IPC_PRIVATE {
            table.keys.insert(key, id);
        }
        Ok(id)
    }

    pub fn remove(&self, id: i32, uid: u32) -> Result<(), SysError> {
        let mut table = self.0.lock();
        let segment = table.files.get(&id).ok_or(SysError::EINVAL)?;
        let ds = segment.shmid_ds.lock();
        if !ds.may_control(uid) {
            return Err(SysError::EPERM);
        }
        let key = ds.perm.key;
        drop(ds);
        table.files.remove(&id);
        if key != super::IPC_PRIVATE {
            table.keys.remove(&key);
        }
        Ok(())
    }
}
