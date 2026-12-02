//! File and filesystem-related syscalls
use core::{any::Any, cmp, ops::DerefMut, ptr::copy_nonoverlapping};

use alloc::{collections::VecDeque, string::{String, ToString}, sync::Arc, vec, vec::Vec};
use hal::{addr::{PhysAddrHal, PhysPageNumHal, VirtAddr, VirtAddrHal}, constant::{Constant, ConstantsHal}, instruction::{Instruction, InstructionHal}, pagetable::PageTableHal, println};
use log::{info, warn};
use strum::FromRepr;
use virtio_drivers::PAGE_SIZE;
use crate::{config::BLOCK_SIZE, drivers::BLOCK_DEVICE, fs::{
    fs::CNXFS, get_filesystem, pipefs::make_pipe, vfs::{dentry::{self, global_find_dentry, global_update_dentry}, file::{open_file, SeekFrom}, fstype::MountFlags, inode::{DirentFileType, InodeMode}, Dentry, DentryState, File}, AtFlags, Kstat, OpenFlags, RenameFlags, RwfFlags, SpliceFlags, StatFs, Xstat, XstatMask, BLKSSZGET
}, mm::{translate_uva_checked, vm::{PageFaultAccessType, UserVmSpaceHal}, UserPtrRaw, UserSliceRaw}, processor::context::SumGuard, task::{fs::{FdFlags, FdInfo}, signal::IntrBySignalFuture, task::TaskControlBlock}, timer::{ffi::TimeSpec, get_current_time_duration}, utils::{block_on, is_page_aligned, Select2Futures, SelectOutput}};
use crate::utils::{
    path::*,
    string::*,
};
use super::{SysResult,SysError};
use crate::processor::processor::{current_processor,current_task,current_user_token};

/// syscall: write
pub async fn sys_write(fd: usize, buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    log::debug!("task {} trying to write fd {}", task.gettid(), fd);
    let file = task.with_fd_table(|table| table.get_writable_file(fd))?;
    if len == 0 {
        return Ok(0);
    }
    let user_buf = 
        UserSliceRaw::new(buf as *mut u8, len)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
    let buf = user_buf.to_ref();
    let ret = file.write(buf).await?;

    // let start = buf & !(Constant::PAGE_SIZE - 1);
    // let end = buf + len;
    // let mut ret = 0;
    // for aligned_va in (start..end).step_by(Constant::PAGE_SIZE) {
    //     let va = aligned_va.max(buf);
    //     let len = (Constant::PAGE_SIZE - (va % Constant::PAGE_SIZE)).min(end - va);
    //     let va = VirtAddr::from(va);
    //     let pa = task.with_mut_vm_space(|vm| {
    //         translate_uva_checked(vm, va, PageFaultAccessType::READ).unwrap()
    //     });
    //     let data = pa.get_slice(len);
    //     ret += file.write(data).await?;
    // }

    return Ok(ret as isize);
}


/// syscall: read
pub async fn sys_read(fd: usize, buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    // log::info!("task {} trying to read fd {} to buf {:#x} with len {:#x}", task.gettid(), fd, buf, len);
    let file = task.with_fd_table(|table| table.get_readable_file(fd))?;
    if len == 0 {
        return Ok(0);
    }
    let user_buf = 
        UserSliceRaw::new(buf as *mut u8, len)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
    let buf = user_buf.to_mut();
    //let ret = file.read(buf).await?;

    let read_future = file.read(buf);
    let current_mask = task.sig_manager.lock().get_sigmask();
    let intr_future = IntrBySignalFuture {
        task: task.clone(),
        mask: current_mask,
    };
    task.set_interruptable();
    task.set_wake_up_sigs(!current_mask);
    let result = Select2Futures::new(read_future, intr_future).await;
    // log::warn!("task {} wake up in reading", task.tid());
    task.set_running();
    match result {
        SelectOutput::Output1(read_ret) => {
           let read_size = read_ret?;
           return Ok(read_size as isize)
        }
        SelectOutput::Output2(_) => {
            log::info!("[sys_read]: read intr by signal");
            return Err(SysError::EINTR);
        }
    }

    // log::info!("[sys_read] fd {fd} len {len} ret {ret}");
    // let start = buf & !(Constant::PAGE_SIZE - 1);
    // let end = buf + len;
    // let mut ret = 0;
    // for aligned_va in (start..end).step_by(Constant::PAGE_SIZE) {
    //     let va = aligned_va.max(buf);
    //     let len = (Constant::PAGE_SIZE - (va % Constant::PAGE_SIZE)).min(end - va);
    //     let va = VirtAddr::from(va);
    //     let pa = task.with_mut_vm_space(|vm| {
    //         translate_uva_checked(vm, va, PageFaultAccessType::WRITE).unwrap()
    //     });
    //     let data = pa.get_slice_mut(len);
    //     let read_size = file.read(data).await?;
    //     ret += read_size;
    //     if read_size < len {
    //         break;
    //     }
    // }
    // log::info!("read size: {ret}");
    // return Ok(ret as isize);
}

/// syscall: close
pub fn sys_close(fd: usize) -> SysResult {
    log::debug!("[sys_close]: close on fd: {}", fd);
    let task = current_task().unwrap();
    task.with_mut_fd_table(|table| table.remove(fd))?;
    Ok(0)
}

/// syscall: lseek
pub fn sys_lseek(fd: usize, offset: isize, whence: usize) -> SysResult {
    #[derive(FromRepr)]
    #[repr(usize)]
    enum Whence {
        SeekSet = 0,
        SeekCur = 1,
        SeekEnd = 2,
        SeekData = 3,
        SeekHold = 4,
    }
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let whence = Whence::from_repr(whence).ok_or(SysError::EINVAL)?;
    let ret = match whence {
        Whence::SeekSet => {
            if offset < 0 {
                return Err(SysError::EINVAL);
            }
            file.seek(SeekFrom::Start(offset as u64))?
        }
        Whence::SeekCur => file.seek(SeekFrom::Current(offset as i64))?,
        Whence::SeekEnd => file.seek(SeekFrom::End(offset as i64))?,
        _ => {
            return Err(SysError::EINVAL)
        }
    };
    log::debug!("[sys_lseek]: ret: {}, file: {}", ret, fd);
    Ok(ret as isize)
}

/// syscall: getcwd
/// The getcwd() function copies an absolute pathname of 
/// the current working directory to the array pointed to by buf, 
/// which is of length size.
/// On success, these functions return a pointer to 
/// a string containing the pathname of the current working directory. 
/// In the case getcwd() and getwd() this is the same value as buf.
/// On failure, these functions return NULL, 
/// and errno is set to indicate the error. 
/// The contents of the array pointed to by buf are undefined on error.
pub fn sys_getcwd(buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap();
    
    task.with_cwd(|cwd| {
        let path = cwd.path();
        if len < path.len() + 1 {
            info!("[sys_getcwd]: buf len too small to recv path");
            return Err(SysError::ERANGE);
        } else {
            if buf == 0 {
                return Err(SysError::EFAULT);
            }
            if (len as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let new_buf = UserSliceRaw::new(buf as *mut u8, len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            new_buf.to_mut()[path.len()..].fill(0 as u8);
            new_buf.to_mut()[..path.len()].copy_from_slice(path.as_bytes());
            return Ok((path.len() + 1) as isize);
        }
    })
}

/// syscall: dup
pub fn sys_dup(old_fd: usize) -> SysResult {
    log::debug!("dup old fd: {}", old_fd);
    let task = current_task().unwrap();
    let new_fd = task.with_mut_fd_table(|table| table.dup_no_flag(old_fd))?;
    Ok(new_fd as isize)
}

/// syscall: dup3
pub fn sys_dup3(old_fd: usize, new_fd: usize, flags: u32) -> SysResult {
    log::debug!("dup3: old_fd = {}, new_fd = {}", old_fd, new_fd);
    let task = current_task().unwrap();
    let flags = OpenFlags::from_bits(flags as i32).ok_or(SysError::EINVAL)?;
    if old_fd == new_fd || !(flags - OpenFlags::O_CLOEXEC).is_empty() {
        return Err(SysError::EINVAL);
    }
    let new_fd = task.with_mut_fd_table(|table| table.dup3(old_fd, new_fd, flags.into()))?;
    Ok(new_fd as isize)
}

/// syscall: openat
/// If the pathname given in pathname is relative, 
/// then it is interpreted relative to the directory referred to by the file descriptor dirfd 
/// (rather than relative to the current working directory of the calling process, 
/// as is done by open(2) for a relative pathname).
/// If pathname is relative and dirfd is the special value AT_FDCWD, 
/// then pathname is interpreted relative to the current working directory of the calling process (like open(2)).
/// If pathname is absolute, then dirfd is ignored.
pub fn sys_openat(dirfd: isize, pathname: *const u8, flags: i32, mode: u32) -> SysResult {
    let open_flags = OpenFlags::from_bits_truncate(flags as i32);
    let at_flags = AtFlags::from_bits_truncate(flags as i32);
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
    )?;
    // log::warn!("path {:?}", path);
    // log::info!("task {} trying to open {}, oflags: {:?}, atflags: {:?}, dirfd {}", task.tid(), path, open_flags, at_flags, dirfd);
    let dentry = at_helper(task.clone(), dirfd, pathname, at_flags)?;
    if open_flags.contains(OpenFlags::O_CREAT) {
        if open_flags.contains(OpenFlags::O_EXCL) && dentry.state() != DentryState::NEGATIVE {
            return Err(SysError::EEXIST);
        }
        if dentry.state() == DentryState::NEGATIVE {
            let path_name = abs_path_to_name(&path).ok_or(SysError::ENOENT)?;
            let dentry_name = abs_path_to_name(&dentry.path()).ok_or(SysError::ENOENT)?;
            if path_name != dentry_name {
                return Err(SysError::ENOENT);
            }
            let parent = dentry.parent().ok_or(SysError::ENOENT)?;
            let mode = creation_mode(&task, mode, InodeMode::FILE);
            let new_inode = parent.inode().ok_or(SysError::ENOENT)?.create(&path_name, mode)?;
            new_inode.inode_inner().set_mode(mode);
            new_inode.inode_inner().set_uid(task.euid() as u32);
            new_inode.inode_inner().set_gid(task.egid() as u32);
            dentry.set_inode(new_inode);
            parent.add_child(dentry.clone());
        }
    }
    if dentry.state() == DentryState::NEGATIVE {
        log::warn!("cannot open {}, not exist", path);
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if open_flags.contains(OpenFlags::O_DIRECTORY) && inode.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    if open_flags.contains(OpenFlags::O_TRUNC) && inode.inode_type() == InodeMode::FILE {
        let _ = inode.truncate(0);
    }
    let file = dentry.open(open_flags).ok_or(SysError::ENOENT)?;
    file.set_flags(open_flags);
    let fd = task.with_mut_fd_table(|table| table.alloc_fd())?;
    let fd_info = FdInfo { file, flags: open_flags.into() };
    task.with_mut_fd_table(|t|t.put_file(fd, fd_info))?;
    log::debug!("return fd {fd}");
    return Ok(fd as isize)
}

/// syscall: mkdirat
/// If the pathname given in pathname is relative, 
/// then it is interpreted relative to the directory referred to by the file descriptor dirfd 
/// (rather than relative to the current working directory of the calling process, 
/// as is done by mkdir(2) for a relative pathname).
/// If pathname is relative and dirfd is the special value AT_FDCWD, 
/// then pathname is interpreted relative to the current working directory of the calling process (like mkdir(2)).
/// If pathname is absolute, then dirfd is ignored.
pub fn sys_mkdirat(dirfd: isize, pathname: *const u8, mode: usize) -> SysResult {
    let task = current_task().unwrap();
    let path = user_path_to_string(
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
    )?;
    let dentry = at_helper(task.clone(), dirfd, pathname, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if dentry.state() != DentryState::NEGATIVE {
        return Err(SysError::EEXIST);
    }
    let parent = dentry.parent().ok_or(SysError::ENOENT)?;
    let name = abs_path_to_name(&path).ok_or(SysError::EINVAL)?;
    let mode = creation_mode(&task, mode as u32, InodeMode::DIR);
    let new_inode = parent.inode().ok_or(SysError::ENOENT)?.create(&name, mode)?;
    new_inode.inode_inner().set_mode(mode);
    new_inode.inode_inner().set_uid(task.euid() as u32);
    new_inode.inode_inner().set_gid(task.egid() as u32);
    dentry.set_inode(new_inode);
    dentry.set_state(DentryState::USED);
    parent.add_child(dentry);
    Ok(0)
}

/// syscall: fstatat
pub fn sys_fstatat(dirfd: isize, pathname: *const u8, stat_buf: usize, flags: i32) -> SysResult {
    let _sum_guard= SumGuard::new();
    let at_flags = AtFlags::from_bits_truncate(flags);
    let o_flags = OpenFlags::from_bits_truncate(flags);
    let task = current_task().unwrap().clone();
    let dentry = at_helper(task.clone(), dirfd, pathname, at_flags)?;
    log::debug!("fstatat dirfd {}, path {}, at_flags {:?}, oflags {:?}", dirfd, dentry.path(), at_flags, o_flags);
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    // debug_assert!(dentry.is_negative() == false);
    inode.clone().access()?;
    let stat = inode.getattr();
    // log::info!("[sys_fstatat]: {} size {}", dentry.path(), stat.st_size);
    let stat_ptr = UserPtrRaw::new(stat_buf as *const Kstat)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    stat_ptr.write(stat);
    Ok(0)
}

/// chdir() changes the current working directory of the calling
/// process to the directory specified in path.
/// On success, zero is returned.  On error, -1 is returned, and errno
/// is set to indicate the error.
pub fn sys_chdir(path: *const u8) -> SysResult {
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
            UserPtrRaw::new(path), 
            &mut task.get_vm_space().lock()
        )?;
    let identity = (task.euid(), task.egid());
    let new_dentry = resolve_search_path(&task, AtFlags::AT_FDCWD.bits() as isize, &path, false, identity)?;
    let inode = new_dentry.inode().ok_or(SysError::ENOENT)?;
    if inode.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    check_mode(inode.as_ref(), identity, X_OK)?;
    task.set_cwd(new_dentry);
    Ok(0)
}

/// The fchdir() function shall be equivalent to chdir() except that
/// the directory that is to be the new current working directory is
/// specified by the file descriptor fildes.
pub fn sys_fchdir(fd: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let dir = task.with_fd_table(|t| t.get_file(fd))?;
    let dentry = dir.dentry().unwrap();
    let inode = dentry.inode().unwrap();
    if !inode.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    log::debug!("[fchdir]: task {} change cwd to {}", task.tid(), dentry.path());
    task.set_cwd(dentry);
    Ok(0)
}


pub const PIPE_BUF_LEN: usize = 16 * PAGE_SIZE;
/// pipe() creates a pipe, a unidirectional data channel 
/// that can be used for interprocess communication. 
/// The array pipefd is used to return two file descriptors 
/// referring to the ends of the pipe. 
/// pipefd[0] refers to the read end of the pipe. 
/// pipefd[1] refers to the write end of the pipe. 
/// Data written to the write end of the pipe is buffered by the kernel 
/// until it is read from the read end of the pipe.
/// todo: support flags
pub fn sys_pipe2(pipe: *mut i32, flags: u32) -> SysResult {
    let task = current_task().unwrap().clone();
    let open_flags = OpenFlags::from_bits_truncate(flags as i32);
    let pipefd = UserSliceRaw::new(pipe, 2)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let (read_file, write_file) = make_pipe(PIPE_BUF_LEN);
    let read_fd = task.with_mut_fd_table(|t| t.alloc_fd())?;
    task.with_mut_fd_table(|t| t.put_file(read_fd, FdInfo { file: read_file, flags: open_flags.into() }))?;
    let write_fd = task.with_mut_fd_table(|t| t.alloc_fd())?;
    task.with_mut_fd_table(|t| t.put_file(write_fd, FdInfo { file: write_file, flags: open_flags.into() }))?;

    log::debug!("read fd: {}, write fd: {}", read_fd, write_fd);
    pipefd.to_mut()[0] = read_fd as i32;
    pipefd.to_mut()[1] = write_fd as i32;
    Ok(0)
}

/// syscall fstat
pub fn sys_fstat(fd: usize, stat_buf: usize) -> SysResult {
    let _sum_guard = SumGuard::new();
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let inode = file.inode()?;
    let stat = inode.getattr();
    log::debug!("[sys_fstat]: fstat file {}, size {}", fd, stat.st_size);
    let stat_ptr = UserPtrRaw::new(stat_buf as *const Kstat)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    stat_ptr.write(stat);
    Ok(0)
}

/// syscall statfs
/// TODO
pub fn sys_statfs(path: usize, buf_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
        UserPtrRaw::new(path as *const u8),
        &mut task.get_vm_space().lock()
    )?;
    let dentry = global_find_dentry(&path)?;
    if dentry.path() != path {
        return Err(SysError::ENOTDIR)
    }
    if dentry.is_negative() {
        return Err(SysError::ENOENT)
    }
    let buf_ptr = UserPtrRaw::new(buf_ptr as *mut StatFs)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let info = StatFs {
        f_type: 0x2011BAB0 as i64,
        f_bsize: BLOCK_SIZE as i64,
        f_blocks: 1 << 27,
        f_bfree: 1 << 26,
        f_bavail: 1 << 20,
        f_files: 1 << 10,
        f_ffree: 1 << 9,
        f_fsid: [0; 2],
        f_namelen: 1 << 8,
        f_frsize: 1 << 9,
        f_flags: 1 << 1 as i64,
        f_spare: [0; 4],
    };
    buf_ptr.write(info);
    Ok(0)
}

/// syscall statx
pub fn sys_statx(dirfd: isize, pathname: *const u8, flags: i32, mask: u32, statx_buf: VirtAddr) -> SysResult {
    let _sum_guard = SumGuard::new();
    let open_flags = OpenFlags::from_bits(flags).ok_or(SysError::EINVAL)?;
    let at_flags = AtFlags::from_bits_truncate(flags);
    let mask = XstatMask::from_bits_truncate(mask);
    let task = current_task().unwrap().clone();
    let path = UserPtrRaw::new(pathname)
        .cstr_slice(&mut task.vm_space.lock())?
        .to_str()
        .unwrap()
        .to_string();

    log::debug!("[sys_statx]: statx dirfd: {}, path: {}, at_flags {:?}, open_flags: {:?}", dirfd, path, at_flags, open_flags);

    let dentry = at_helper(task.clone(), dirfd, pathname, at_flags)?;
    if dentry.state() == DentryState::NEGATIVE && dentry.inode().is_none() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().unwrap();
    let statx_ptr = statx_buf.0 as *mut Xstat;
    let statx = inode.getxattr(mask);
    unsafe {
        statx_ptr.write(statx);
    }
    Ok(0)
}


/// syscall: syslog
/// TODO: unimplement
pub fn sys_syslog(_log_type: usize, _bufp: usize, _len: usize) -> SysResult {
    Ok(0)
}



/// Write Linux dirent64 records, with an opaque cursor for the next entry.
pub fn sys_getdents64(fd: usize, buf: usize, len: usize) -> SysResult {
    const NAME_OFFSET: usize = 19;
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    let directory = file.dentry().ok_or(SysError::ENOTDIR)?;
    if !directory.inode().ok_or(SysError::ENOENT)?.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    let children = directory.load_child_dentry()?;
    let user_buf = UserSliceRaw::new(buf as *mut u8, len)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let output = user_buf.to_mut();
    let mut written = 0;
    for (index, child) in children.iter().enumerate().skip(file.pos()) {
        let name = child.name().as_bytes();
        let size = (NAME_OFFSET + name.len() + 1 + 7) & !7;
        if size > output.len() - written {
            if written == 0 {
                return Err(SysError::EINVAL);
            }
            break;
        }
        let inode = child.inode().ok_or(SysError::ENOENT)?;
        let record = &mut output[written..written + size];
        record.fill(0);
        record[..8].copy_from_slice(&(inode.inode_inner().ino as u64).to_ne_bytes());
        record[8..16].copy_from_slice(&((index + 1) as i64).to_ne_bytes());
        record[16..18].copy_from_slice(&(size as u16).to_ne_bytes());
        record[18] = DirentFileType::from_inode_mode(inode.inode_inner().mode()).bits();
        record[NAME_OFFSET..NAME_OFFSET + name.len()].copy_from_slice(name);
        written += size;
        file.set_pos(index + 1);
    }
    Ok(written as isize)
}

/// unlink() deletes a name from the filesystem.  If that name was the
/// last link to a file and no processes have the file open, the file
/// is deleted and the space it was using is made available for reuse.
/// If the name was the last link to a file but any processes still
/// have the file open, the file will remain in existence until the
/// last file descriptor referring to it is closed.
/// If the name referred to a symbolic link, the link is removed.
/// If the name referred to a socket, FIFO, or device, the name for it
/// is removed but processes which have the object open may continue to use it.
/// (todo): now only remove, but not check for remaining referred.
pub fn sys_unlinkat(dirfd: isize, pathname: *const u8, flags: i32) -> SysResult {
    const AT_REMOVEDIR: i32 = 0x200;
    if flags & !AT_REMOVEDIR != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
        )?;
    if path == "." {
        return Err(SysError::EINVAL)
    }
    log::debug!("[sys_unlinkat]: task {} unlink {}", task.tid(), path);
    let dentry = at_helper(task.clone(), dirfd, pathname, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if dentry.parent().is_none() {
        warn!("cannot unlink root!");
        return Err(SysError::ENOENT);
    }
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().unwrap();
    inode.is_unlinkable()?;
    let inode_mode = inode.inode_inner().mode();
    let is_dir = inode_mode.get_type() == InodeMode::DIR;
    if flags == AT_REMOVEDIR && !is_dir {
        return Err(SysError::ENOTDIR);
    } else if flags != AT_REMOVEDIR && is_dir {
        return Err(SysError::EISDIR);
    }

    // further error check
    if is_dir {
        if dentry.path() == task.cwd().path() {
            return Err(SysError::EINVAL)
        }
        if !dentry.children().is_empty() {
            return Err(SysError::ENOTEMPTY)
        }
    }

    // should clear inode first to drop inode (flush datas to disk)
    dentry.clear_inode();
    inode.clean_cached();
    drop(inode);
    // use parent inode to remove the inode in the fs
    let name = dentry.name();
    let parent = dentry.parent().unwrap();
    parent.inode().unwrap().remove(&name, inode_mode)
        .map_err(|e| SysError::from_repr(e.abs()).unwrap_or(SysError::EIO))?;
    parent.remove_child(&name);
    dentry::global_uncache_dentry(&dentry);

    Ok(0)
}

/// syscall: symlinkat
pub fn sys_symlinkat(old_path_ptr: *const u8, new_dirfd: isize, new_path_ptr: *const u8) -> SysResult {
    let task = current_task().unwrap().clone();
    let old_path = user_path_to_string(
        UserPtrRaw::new(old_path_ptr), 
        &mut task.get_vm_space().lock())?;
    let new_path = user_path_to_string(
        UserPtrRaw::new(new_path_ptr), 
        &mut task.get_vm_space().lock())?;
    if old_path.is_empty() || new_path.is_empty() {
        return Err(SysError::ENOENT);
    }
    log::info!("[sys_symlinkat] task {}, sym-link old path {} to new path {}, fd {new_dirfd}", task.tid(), old_path, new_path);
    let (parent_path, name) = match new_path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some(parts) => parts,
        None => (".", new_path.as_str()),
    };
    if name.is_empty() || name == "." || name == ".." {
        let existing = at_helper1(task, new_dirfd, &new_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        return Err(if existing.is_negative() { SysError::ENOENT } else { SysError::EEXIST });
    }
    let parent = at_helper1(task, new_dirfd, parent_path, AtFlags::empty())?;
    let directory = parent.inode().ok_or(SysError::ENOENT)?;
    if directory.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    let link = parent.clone().walk(name)?;
    if !link.is_negative() {
        return Err(SysError::EEXIST);
    }
    let inode = directory.symlink(&old_path, &link.path())?;
    link.set_inode(inode);
    parent.add_child(link);
    Ok(0)
}

fn chmod_inode(inode: &dyn crate::fs::vfs::Inode, uid: i32, mode: u32) -> SysResult {
    let metadata = inode.inode_inner();
    if uid != 0 && uid as u32 != metadata.uid() {
        return Err(SysError::EPERM);
    }
    let permissions = InodeMode::from_bits_truncate(mode & 0o7777);
    metadata.set_mode(inode.inode_type() | permissions);
    Ok(0)
}

/// Modify the permissions of a file relative to a directory descriptor.
pub fn sys_fchmodat(dirfd: isize, pathname: *const u8, mode: u32, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let uid = task.euid();
    let dentry = at_helper(task, dirfd, pathname, AtFlags::from_bits_truncate(flags))?;
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    chmod_inode(inode.as_ref(), uid, mode)
}

/// Modify the permissions of an open file.
pub fn sys_fchmod(fd: isize, mode: u32) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd as usize))?;
    let inode = file.inode()?;
    chmod_inode(inode.as_ref(), task.euid(), mode)
}

/// change the owner and group of a file
pub fn sys_fchownat(dirfd: isize, pathname: *const u8, uid: i32, gid: i32, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    log::info!("[fchownat] at_flags {:?} flags {:#x}", at_flags, flags);
    if flags != 0 && !at_flags
    .intersection(!(AtFlags::AT_EMPTY_PATH | AtFlags::AT_SYMLINK_NOFOLLOW)).is_empty() {
        return Err(SysError::EINVAL);
    }
    let path = user_path_to_string(
        UserPtrRaw::new(pathname), 
        &mut task.get_vm_space().lock())?;
    log::info!("[sys_fchownat] path {} owner {}, gid {}", path, uid, gid);
    let dentry = at_helper(task, dirfd, pathname, at_flags)?;
    if dentry.is_negative() && dentry.inode().is_none() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().unwrap();
    if gid != -1 {
        inode.inode_inner().set_gid(gid as u32);
    }
    if uid != -1 {
        inode.inode_inner().set_uid(uid as u32);
    }
    let old_mode = inode.inode_inner().mode();
    let inode_type = old_mode.get_type();
    let new_mode = if !old_mode.contains(InodeMode::GROUP_EXEC) {
        old_mode.intersection(!InodeMode::SET_UID)
    } else {
        old_mode.intersection(!(InodeMode::SET_GID | InodeMode::SET_UID))
    };
    inode.inode_inner().set_mode(new_mode | inode_type);
    Ok(0)
}


pub fn sys_fchown(fd: isize, uid: i32, gid: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd as usize))?;
    let inode = file.inode().unwrap();
    if gid != -1 {
        inode.inode_inner().set_gid(gid as u32);
    }
    if uid != -1 {
        inode.inode_inner().set_uid(uid as u32);
    }
    let old_mode = inode.inode_inner().mode();
    let inode_type = old_mode.get_type();
    let new_mode = if !old_mode.contains(InodeMode::GROUP_EXEC) {
        old_mode.intersection(!InodeMode::SET_UID)
    } else {
        old_mode.intersection(!(InodeMode::SET_GID | InodeMode::SET_UID))
    };
    inode.inode_inner().set_mode(new_mode | inode_type);
    Ok(0)
}

/// syscall: readlinkat
/// does not append
/// a terminating null byte to buf.  It will (silently) truncate the
/// contents (to a length of bufsiz characters), in case the buffer is
/// too small to hold all of the contents.
pub fn sys_readlinkat(dirfd: isize, pathname: *const u8, buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let dentry = at_helper(task.clone(), dirfd, pathname, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    log::debug!("[sys_readlinkat]: reading link {}", dentry.path());
    if dentry.state() == DentryState::NEGATIVE {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if inode.inode_inner().mode() != InodeMode::LINK {
        return Err(SysError::EINVAL);
    }
    
    let path = inode.readlink()?;
    if len as isize <= 0 {
        return Err(SysError::EINVAL);
    }
    let new_buf = UserSliceRaw::new(buf as *mut u8, len)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EINVAL)?;
    if len > path.len() {
        new_buf.to_mut()[path.len()..].fill(0u8);
    }
    let copy_size = cmp::min(len, path.len());
    new_buf.to_mut()[..copy_size].copy_from_slice(&path.as_bytes()[..copy_size]);
    return Ok(path.len() as isize)
}

/// syscall: utimensat
/// The utime() system call changes the access and modification times
/// of the inode specified by filename to the actime and modtime
/// fields of times respectively.  The status change time (ctime) will
/// be set to the current time, even if the other time stamps don't
/// actually change.
pub fn sys_utimensat(dirfd: isize, pathname: *const u8, times: usize, flags: i32) -> SysResult {
    const UTIME_NOW: usize = 0x3fffffff;
    const UTIME_OMIT: usize = 0x3ffffffe;
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    log::debug!("[sys_utimensat]: dirfd {}, pathname ptr {:#x}, flags {:?}", dirfd, pathname as usize, at_flags);
    if dirfd as i32 != AtFlags::AT_FDCWD.bits() && pathname.is_null() && at_flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW) {
        return Err(SysError::EINVAL)
    }
    // VERSIONS: .... To support this, the Linux
    // utimensat() system call implements a nonstandard feature: if
    // pathname is NULL, then the call modifies the timestamps of the
    // file referred to by the file descriptor dirfd
    let inode = if pathname.is_null() {
        let file = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
        file.inode().unwrap()
    } else {
        let dentry = at_helper(task.clone(), dirfd, pathname, at_flags)?;
        log::debug!("[sys_utimensat]: path: {}", dentry.path());
        if dentry.is_negative() {
            return Err(SysError::ENOENT);
        }
        dentry.inode().unwrap()
    };
    
    let inner = inode.inode_inner();
    
    let current_time = TimeSpec::from(get_current_time_duration());
    if times == 0 {
        inner.set_atime(current_time);
        inner.set_ctime(current_time);
        inner.set_mtime(current_time);
    } else {
        let times_ptr =
            UserSliceRaw::new(times as *mut TimeSpec, 2)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let times = times_ptr.to_mut();
        log::debug!("[sys_utimensat] times {:?}", times);
        match times[0].tv_nsec {
            UTIME_NOW => inner.set_atime(current_time),
            UTIME_OMIT => {}
            _ => inner.set_atime(times[0]),
        }
        match times[1].tv_nsec {
            UTIME_NOW => *inner.mtime.lock() = current_time,
            UTIME_OMIT => {}
            _ => inner.set_mtime(times[1]),
        }
        inner.set_ctime(current_time);
    }
    Ok(0)
}

/// syscall: mount
/// (todo)
pub fn sys_mount(
    source: *const u8,
    target: *const u8,
    fstype: *const u8,
    _flags: u32,
    _data: usize,
) -> SysResult {
    let task = current_task().unwrap().clone();
    let source_path = user_path_to_string(
        UserPtrRaw::new(source),
        &mut task.get_vm_space().lock()
    )?;
    let target_path = user_path_to_string(
        UserPtrRaw::new(target),
        &mut task.get_vm_space().lock()
    )?;
    let fs_type = user_path_to_string(
        UserPtrRaw::new(fstype),
        &mut task.get_vm_space().lock()
    )?;
    log::info!("source {}, target {}, fstype {}", source_path, target_path, fs_type);
    /*
    let _source_path = user_path_to_string(source).unwrap();
    let target_path = user_path_to_string(target).unwrap();
    let flags = MountFlags::from_bits(flags).unwrap();
    let fat32_type = get_filesystem("fat32");
    let dev = Some(BLOCK_DEVICE.clone());
    let parent_path = abs_path_to_parent(&target_path).unwrap();
    let name = abs_path_to_name(&target_path).unwrap();
    let parent = global_find_dentry(&parent_path);

    fat32_type.mount(&name, Some(parent), flags, dev);
    */
    Ok(0)
}

/// fake unmount
pub fn sys_umount2(_target: *const u8, _flags: u32) -> SysResult {
    Ok(0)
}

/// syscall: ioctl
pub fn sys_ioctl(fd: usize, cmd: usize, arg: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    // early match
    match cmd {
        BLKSSZGET => return Ok(BLOCK_SIZE as isize),
        _ => {}
    }
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    file.ioctl(cmd, arg)
}

/* torvalds/linux/include/uapi/asm-generic/fcntl.h */
#[derive(FromRepr, Debug, Eq, PartialEq, Clone, Copy, Default)]
#[allow(non_camel_case_types)]
#[allow(missing_docs)]
#[repr(isize)]
pub enum FcntlOp {
    F_DUPFD = 0,
    F_GETFD = 1,
    F_SETFD = 2,
    F_GETFL = 3,
    F_SETFL = 4,
    F_GETLK	= 5,
    F_SETLK	= 6,
    F_SETLKW = 7,
    F_SETOWN = 8,	/* for sockets. */
    F_GETOWN = 9,	/* for sockets. */
    F_SETSIG = 10,	/* for sockets. */
    F_GETSIG = 11,	/* for sockets. */
    F_GETLK64 = 12,	/*  using 'struct flock64' */
    F_SETLK64 = 13,
    F_SETLKW64 = 14,
    F_SETOWN_EX = 15,
    F_GETOWN_EX	= 16,
    F_GETOWNER_UIDS	= 17,
    F_DUPFD_CLOEXEC = 1030,
    F_SETPIPE_SZ = 1031,
    F_GETPIPE_SZ = 1032,
    #[default]
    F_UNIMPL,
}

/// syscall: fcntl
pub fn sys_fnctl(fd: usize, op: isize, arg: usize) -> SysResult {
    let op = FcntlOp::from_repr(op).unwrap_or_default();
    let task = current_task().unwrap().clone();
    log::debug!("[fcntl] op {:?}", op);
    match op {
        FcntlOp::F_DUPFD => {
            // Duplicate the file descriptor fd using the lowest-numbered
            // available file descriptor greater than or equal to arg.
            let new_fd = task.with_mut_fd_table(|t| t.dup_with_bound(fd, arg, OpenFlags::empty().into()))?;
            Ok(new_fd as isize)
        }
        FcntlOp::F_DUPFD_CLOEXEC => {
            // As for F_DUPFD, but additionally set the close-on-exec flag
            // for the duplicate file descriptor.
            let new_fd = task.with_mut_fd_table(|t| t.dup_with_bound(fd, arg, OpenFlags::O_CLOEXEC.into()))?;
            Ok(new_fd as isize)
        }
        FcntlOp::F_GETFD => {
            // Return (as the function result) the file descriptor flags;
            // arg is ignored.
            let fd_info = task.with_fd_table(|t| t.get_fd_info(fd))?;
            Ok(fd_info.flags().bits() as isize)
        }
        FcntlOp::F_SETFD => {
            let fd_flags = FdFlags::from_bits_truncate(arg as u8);
            task.with_mut_fd_table(|table| {
                let fd_info = table.get_mut_fd_info(fd)?;
                fd_info.set_flags(fd_flags);
                Ok(0)
            })
        }
        FcntlOp::F_GETFL => {
            let file = task.with_fd_table(|table| table.get_file(fd))?;
            Ok(file.flags().bits() as _)
        }
        FcntlOp::F_SETFL => {
            let flags = OpenFlags::from_bits_truncate(arg as _);
            let mask = OpenFlags::O_APPEND | OpenFlags::O_ASYNC | 
                OpenFlags::O_DIRECT | OpenFlags::O_NOATIME | OpenFlags::O_NONBLOCK;
            log::debug!("set flags {:?}, {:#x} ,raw flags {:#x}", flags, flags.bits(), arg);
            let file = task.with_fd_table(|table| table.get_file(fd))?;
            let old_flags = file.flags();
            file.set_flags(old_flags.masked_set_flags(flags, mask));
            Ok(0)
        }
        _ => {
            log::warn!("fcntl cmd: {op:?} not implemented");
            Ok(0)
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
#[allow(missing_docs)]
pub struct IoVec {
    pub base: usize,
    pub len: usize,
}

pub const IOV_MAX: usize = 1024;

/// The readv() system call reads iovcnt buffers from the file
/// associated with the file descriptor fd into the buffers described
/// by iov ("scatter input").
pub async fn sys_readv(fd: usize, iov: usize, iovcnt: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_readable_file(fd))?;
    if (iovcnt as isize) < 0 {
        return Err(SysError::EINVAL);
    }
    let iovs = UserSliceRaw::new(iov as *const IoVec, iovcnt)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let mut totol_len = 0usize;
    // let mut offset = file.pos();
    for (i, iov) in iovs.to_ref().iter().enumerate() {
        if iov.len == 0 {
            continue;
        }
        log::debug!("[sys_readv]: iov[{}], ptr: {:#x}, len: {}, read from file pos {}", i, iov.base, iov.len, file.pos());
        
        let iov_buf =
            UserSliceRaw::new(iov.base as *mut u8, iov.len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
        let ret = file.read(iov_buf.to_mut()).await?;
        totol_len += ret;
        // offset += ret;
    }
    // assert!(offset == file.pos());
    Ok(totol_len as isize)
}

/// The writev() function shall be equivalent to write(), except as
/// described below. The writev() function shall gather output data
/// from the iovcnt buffers specified by the members of the iov array:
/// iov[0], iov[1], ..., iov[iovcnt-1].
pub async fn sys_writev(fd: usize, iov: usize, iovcnt: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_writable_file(fd))?;
    let iovs = UserSliceRaw::new(iov as *const IoVec, iovcnt)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EINVAL)?;
    let mut totol_len = 0usize;
    for (i, iov) in iovs.to_ref().iter().enumerate() {
        if iov.len == 0 {
            continue;
        }
        if (iov.len as isize) < 0 {
            return Err(SysError::EINVAL)
        }

        log::debug!("[sys_writev]: iov[{}], ptr: {:#x}, len: {}, file pos {}", i, iov.base, iov.len, file.pos());

        let iov_buf =
            UserSliceRaw::new(iov.base as *mut u8, iov.len)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
        let ret = file.write(iov_buf.to_ref()).await?;
        totol_len += ret;
    }
    Ok(totol_len as isize)
}

/// pread() reads up to count bytes from file descriptor fd at offset
/// offset (from the start of the file) into the buffer starting at buf.  
/// The file offset is not changed.
/// TODOS: now mostly copy from sys_read; need to deal with file offset under multi-thread
/// UGLY: now reset file offset, try to add a read_at method for file?
pub async fn sys_pread(fd: usize, buf: usize, count: usize, offset: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    log::debug!("[sys_pread] task {} try to read fd {} to buf {:#x} at offset {}, len {}", task.tid(), fd, buf, offset, count);
    let file = task.with_fd_table(|t| t.get_readable_file(fd))?;
    if (offset as isize) < 0 {
        return Err(SysError::EINVAL);
    }
    if file.inode()?.inode_type().contains(InodeMode::DIR) {
        return Err(SysError::EISDIR);
    }
    let user_buf =
        UserSliceRaw::new(buf as *mut u8, count)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
    let ret = file.read_at(offset, user_buf.to_mut()).await?;
    Ok(ret as isize)
}

/// pwrite() writes up to count bytes from the buffer starting at buf 
/// to the file descriptor fd at offset offset. 
/// The file offset is not changed.
/// NOTICE: see pread
pub async fn sys_pwrite(fd: usize, buf: usize, count: usize, offset: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    log::debug!("[sys_pwrite] task {} try to read fd {} to buf {:#x} at offset {}, len {}", task.tid(), fd, buf, offset, count);
    let file = task.with_fd_table(|t| t.get_writable_file(fd))?;
    let user_buf = 
        UserSliceRaw::new(buf as *mut u8, count)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EINVAL)?;
    let ret = file.write_at(offset, user_buf.to_ref()).await?;
    log::debug!("finish pwrite return {}", ret);
    Ok(ret as isize)
}

/// The preadv() system call combines the functionality of readv() and pread(2).
///  It performs the same task as readv(), but adds a fourth argument, offset, 
/// which specifies the file offset at which the input operation is to be performed.
pub async fn sys_preadv(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> SysResult {
    sys_preadv2(fd, iov, iovcnt, offset, 0).await
}

/// The pwritev() system call combines the functionality of writev() and pwrite(2). 
/// It performs the same task as writev(), but adds a fourth argument, offset, 
/// which specifies the file offset at which the output operation is to be performed.
pub async fn sys_pwritev(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> SysResult {
    sys_pwritev2(fd, iov, iovcnt, offset, 0).await
}


/// These system calls are similar to preadv() and pwritev() calls,
/// but add a fifth argument, flags, which modifies the behavior on a
/// per-call basis.
pub async fn sys_preadv2(fd: usize, iov: usize, iovcnt: usize, offset: usize, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_readable_file(fd))?;
    let flags = RwfFlags::from_bits_truncate(flags);
    info!("preadv2 using flags: {:?}", flags);
    file.inode()?.inode_type().is_dir_err()?;
    if iovcnt > IOV_MAX {
        return Err(SysError::EINVAL);
    }
    if (offset as isize) < 0 && !flags.contains(RwfFlags::RWF_APPEND) {
        return Err(SysError::EINVAL);
    }
    let iovs = UserSliceRaw::new(iov as *const IoVec, iovcnt)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let mut totol_len = 0usize;
    let mut current_offset = offset;
    for (i, iov) in iovs.to_ref().iter().enumerate() {
        if iov.len == 0 {
            continue;
        }
        if (iov.len as isize) < 0 {
            return Err(SysError::EINVAL);
        }
        log::info!("[sys_preadv]: iov[{}], ptr: {:#x}, len: {}, read from file pos {current_offset}", i, iov.base, iov.len);
        
        let iov_buf =
            UserSliceRaw::new(iov.base as *mut u8, iov.len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
        let ret = if flags.contains(RwfFlags::RWF_APPEND) {
            let old_pos = file.pos();
            let read_size = file.read_at(old_pos, iov_buf.to_mut()).await?;
            if (offset as isize) == -1 {
                file.set_pos(old_pos + read_size);
            }
            read_size
        } else {
            file.read_at(current_offset, iov_buf.to_mut()).await?
        };
        if ret == 0 {
            break;
        }
        totol_len += ret;
        current_offset += ret;
    }
    // assert!(offset == file.pos());
    Ok(totol_len as isize)
}



pub async fn sys_pwritev2(fd: usize, iov: usize, iovcnt: usize, offset: usize, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_writable_file(fd))?;
    let flags = RwfFlags::from_bits_truncate(flags);
    info!("pwritev2 using flags {:?}", flags);
    
    if file.inode()?.inode_type() == InodeMode::DIR {
            return Err(SysError::EISDIR);
    }

    let iovs = UserSliceRaw::new(iov as *const IoVec, iovcnt)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let mut total_len = 0usize;
    
    if (offset as isize) < 0 && !flags.contains(RwfFlags::RWF_APPEND) {
        return Err(SysError::EINVAL)
    }

    let mut current_offset = offset;
    for (i, iov) in iovs.to_ref().iter().enumerate() {
        if iov.len == 0 {
            continue;
        }
        if (iov.len as isize) < 0 {
            return Err(SysError::EINVAL);
        }
        if total_len + iov.len < total_len {
            return Err(SysError::EINVAL);
        }
        log::debug!("[sys_pwritev]: iov[{}], ptr: {:#x}, len: {:#x}, file pos {}", i, iov.base, iov.len, file.pos());

        let iov_buf =
            UserSliceRaw::new(iov.base as *const u8, iov.len)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;

        let ret = if flags.contains(RwfFlags::RWF_APPEND) {
            let old_pos = file.pos();
            let write_size = file.write_at(old_pos, iov_buf.to_ref()).await?;
            if (offset as isize) == -1 {
                file.set_pos(old_pos + write_size);
            }
            write_size
        } else {
            file.write_at(current_offset, iov_buf.to_ref()).await?
        };
        total_len += ret;
        current_offset += ret;

    }
    Ok(total_len as isize)
}

/// If fd is opened for writing, the vmsplice() system call maps
/// nr_segs ranges of user memory described by iov into a pipe.  If fd
/// is opened for reading, the vmsplice() system call fills nr_segs
/// ranges of user memory described by iov from a pipe.  The file
/// descriptor fd must refer to a pipe.
/// TODOS: now write into pipe instead of mapping memory
pub async fn sys_vmsplice(fd: usize, iovs_ptr: usize, nr_segs: usize, flags: u32) -> SysResult {
    
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let flags = SpliceFlags::from_bits_truncate(flags);
    if file.inode()?.inode_type() != InodeMode::FIFO {
        return Err(SysError::EBADF);
    }
    let is_read = file.readable();
    if nr_segs > IOV_MAX {
        return Err(SysError::EINVAL);
    }

    let iovs = UserSliceRaw::new(iovs_ptr as *const IoVec, nr_segs)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    let mut total_size = 0usize;
    for iov in iovs.to_ref().iter() {
        if iov.len == 0 {
            continue;
        }
        log::info!("[sys_vmsplice]: ptr: {:#x}, len: {:#x}", iov.base, iov.len);
        if flags.contains(SpliceFlags::SPLICE_F_GIFT) {
            if !is_page_aligned(iov.len) | !is_page_aligned(iov.base) {
                return Err(SysError::EINVAL);
            }
        }
        let ret = if is_read {
            let iov_buf = UserSliceRaw::new(iov.base as *const u8, iov.len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            file.read(iov_buf.to_mut()).await?
        } else {
            let iov_buf = UserSliceRaw::new(iov.base as *const u8, iov.len)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            file.write(iov_buf.to_ref()).await?
        };
        total_size += ret;
    }
    Ok(total_size as isize)
}

/// sendfile() copies data between one file descriptor and another.
/// If offset is not NULL, then it points to a variable holding the
/// file offset from which sendfile() will start reading data from
/// in_fd.  When sendfile() returns, this variable will be set to the
/// offset of the byte following the last byte that was read. 
/// 
/// If offset is not NULL, then sendfile() does not modify the file
/// offset of in_fd; otherwise the file offset is adjusted to reflect
/// the number of bytes read from in_fd.
/// 
/// If offset is NULL, then data will be read from in_fd starting at
/// the file offset, and the file offset will be updated by the call.
pub async fn sys_sendfile(out_fd: usize, in_fd: usize, offset: usize, count: usize) -> SysResult {
    info!("[sys_sendfile]: out fd: {out_fd}, in fd: {in_fd}, offset: {offset}, count: {:#x}", count);
    let task = current_task().unwrap().clone();
    let in_file = task.with_fd_table(|t| t.get_readable_file(in_fd))?;
    let out_file = task.with_fd_table(|t| t.get_writable_file(out_fd))?;
    let mut buf = vec![0u8; count];
    
    let len;
    if offset == 0 {
        len = in_file.read(&mut buf).await?;
    } else {
        let off_ptr = {
        UserPtrRaw::new(offset as *mut usize)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?
        };
        let off = off_ptr.to_mut();
        if (*off as isize) < 0 {
            return Err(SysError::EINVAL);
        }
        len = in_file.read_at(*off, &mut buf).await?;
        *off += len;
    }
    let ret = out_file.write(&buf[..len]).await?;
    Ok(ret as isize)
}

/// splice() moves data between two file descriptors without copying
/// between kernel address space and user address space.  It transfers
/// up to size bytes of data from the file descriptor fd_in to the
/// file descriptor fd_out, where one of the file descriptors must
/// refer to a pipe.
pub async fn sys_splice(in_fd: usize, in_off_ptr: usize, out_fd: usize, out_off_ptr: usize, size: usize, _flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let in_file = task.with_fd_table(|t| t.get_readable_file(in_fd))?;
    let out_file = task.with_fd_table(|t| t.get_writable_file(out_fd))?;
    in_file.inode()?.support_splice()?;
    out_file.inode()?.support_splice()?;
    let in_is_pipe = in_file.inode()?.inode_type() == InodeMode::FIFO;
    let out_is_pipe = out_file.inode()?.inode_type() == InodeMode::FIFO;
    log::info!("in_is_pipe {in_is_pipe}, out_is_pipe {out_is_pipe}");

    // cannot refer to the same pipe
    if in_is_pipe && out_is_pipe && in_file.inode()?.inode_inner().ino == out_file.inode()?.inode_inner().ino {
        return Err(SysError::EINVAL)
    }

    let mut buf = vec![0u8; size];
    if !in_is_pipe && !out_is_pipe {
        return Err(SysError::EINVAL);
    }
    let read_size = if in_is_pipe {
        if !in_file.readable() {
            return Err(SysError::EBADF);
        }
        if in_off_ptr != 0 {
            return Err(SysError::ESPIPE);
        }
        in_file.read(&mut buf).await?
    } else {
        if in_off_ptr == 0 {
            in_file.read(&mut buf).await?
        } else {
            let in_off_ptr = UserPtrRaw::new(in_off_ptr as *mut usize)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            let in_off = in_off_ptr.to_mut();
            if (*in_off as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let read_size = in_file.read_at(*in_off, &mut buf).await?;
            *in_off += read_size;
            read_size
        }
    };

    let write_size = if out_is_pipe {
        if !out_file.writable() {
            return Err(SysError::EBADF);
        }
        if out_off_ptr != 0 {
            return Err(SysError::ESPIPE);
        }
        out_file.write(&mut buf[..read_size]).await?
    } else {
        if out_off_ptr == 0 {
            out_file.write(&buf[..read_size]).await?
        } else {
            let out_off_ptr = UserPtrRaw::new(out_off_ptr as *mut usize)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            let out_off = out_off_ptr.to_mut();
            if (*out_off as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let write_size = out_file.write_at(*out_off, &buf[..read_size]).await?;
            *out_off += write_size;
            write_size
        }
    };
    Ok(write_size as isize)
}

/// syscall: copy file range
/// It copies up to size bytes of data from the source
/// file descriptor fd_in to the target file descriptor fd_out,
/// overwriting any data that exists within the requested range of the
/// target file.
pub async fn sys_copy_file_range(in_fd: usize, in_off_ptr: usize, out_fd: usize, out_off_ptr: usize, len: usize, _flags: u32) -> SysResult {
    let task = current_task().unwrap().clone();
    log::info!("[sys_copy_file_range] in fd {in_fd}, in_off_ptr {:#x}, out fd {out_fd}, out_off_ptr {:#x}, len {len}", in_off_ptr, out_off_ptr);
    let in_file = task.with_fd_table(|t| t.get_readable_file(in_fd))?;
    let out_file = task.with_fd_table(|t| t.get_writable_file(out_fd))?;
    let mut buf = vec![0u8; len];

    let read_size = if in_off_ptr == 0 {
        in_file.read(&mut buf).await?
    } else {
        let in_off_ptr = UserPtrRaw::new(in_off_ptr as *mut isize)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let in_off = in_off_ptr.to_mut();
        if *in_off < 0 {
            return Err(SysError::EINVAL);
        }
        let read_size = in_file.read_at(*in_off as usize, &mut buf).await?;
        *in_off += read_size as isize;
        read_size
    };

    let write_size = if out_off_ptr == 0{
        out_file.write(&buf[..read_size]).await?
    } else {
        let out_off_ptr = UserPtrRaw::new(out_off_ptr as *mut isize)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let out_off = out_off_ptr.to_mut();
        if *out_off < 0 {
            return Err(SysError::EINVAL);
        }
        let write_size = out_file.write_at(*out_off as usize, &buf[..read_size]).await?;
        *out_off += write_size as isize;
        write_size
    };

    log::info!("read size {read_size}, write size {write_size}");

    Ok(read_size as isize)
}

/// syscall: linkat
/// link() creates a new link (also known as a hard link) to an existing file.
/// The linkat() system call operates in exactly the same way as link(2), 
pub fn sys_linkat(old_dirfd: isize, old_pathname: *const u8, new_dirfd: isize, new_pathname: *const u8, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    let old_dentry = at_helper(task.clone(), old_dirfd, old_pathname, at_flags)?;
    let new_dentry = at_helper(task.clone(), new_dirfd, new_pathname, at_flags)?;
    log::debug!("[sys_linkat]: try to create hard link between {} {}", old_dentry.path(), new_dentry.path());
    let old_inode = old_dentry.inode().ok_or(SysError::ENOENT)?;
    log::debug!("[sys_linkat]: old inode size {}", old_inode.inode_inner().size());
    log::debug!("[sys_linkat]: old inode getattr size {}", old_inode.getattr().st_size);
    old_inode.link(&new_dentry.path())?;
    new_dentry.set_inode(old_inode);
    new_dentry.set_state(DentryState::USED);
    let parent = new_dentry.parent().ok_or(SysError::ENOENT)?;
    parent.add_child(new_dentry);
    Ok(0)
}

pub const F_OK: i32 = 0;
pub const X_OK: i32 = 1;
pub const W_OK: i32 = 2;
pub const R_OK: i32 = 4;
/// syscall: faccessat
/// access() checks whether the calling process can access the file
/// pathname.  If pathname is a symbolic link, it is dereferenced.
pub const AT_EACCESS: i32 = 0x200;

pub fn sys_faccessat2(dirfd: isize, pathname: *const u8, mode: i32, flags: i32) -> SysResult {
    let lookup_flags = AtFlags::AT_EMPTY_PATH | AtFlags::AT_SYMLINK_NOFOLLOW;
    if flags & !(AT_EACCESS | lookup_flags.bits()) != 0 || mode & !(R_OK | W_OK | X_OK) != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let (uid, gid) = if flags & AT_EACCESS != 0 {
        (task.euid(), task.egid())
    } else {
        (task.ruid(), task.rgid())
    };
    let at_flags = AtFlags::from_bits_truncate(flags) & lookup_flags;
    let path = if pathname.is_null() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        String::new()
    } else {
        user_path_to_string(UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?
    };
    let dentry = if path.is_empty() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        at_helper1(task, dirfd, &path, at_flags)?
    } else {
        resolve_search_path(&task, dirfd, &path, at_flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW), (uid, gid))?
    };
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    check_mode(inode.as_ref(), (uid, gid), mode)
}

fn check_mode(inode: &dyn crate::fs::vfs::Inode, (uid, gid): (i32, i32), mode: i32) -> SysResult {
    let metadata = inode.inode_inner();
    let permissions = metadata.mode();
    if uid == 0 {
        if mode & X_OK != 0 && permissions.get_type() == InodeMode::FILE && permissions.bits() & 0o111 == 0 {
            return Err(SysError::EACCES);
        }
        return Ok(0);
    }
    let shift = if uid as u32 == metadata.uid() {
        6
    } else if gid as u32 == metadata.gid() {
        3
    } else {
        0
    };
    let allowed = (permissions.bits() >> shift) & 7;
    if allowed & mode as u32 != mode as u32 {
        return Err(SysError::EACCES);
    }
    Ok(0)
}

/// The path and descriptor interfaces resolve the same tmpfs inode.
pub fn sys_xattr(id: super::SyscallId, args: [usize; 6]) -> SysResult {
    use super::SyscallId::*;
    use crate::fs::tmpfs::inode::TmpInode;

    const XATTR_NAME_MAX: usize = 255;
    const XATTR_SIZE_MAX: usize = 65536;
    const XATTR_CREATE: usize = 1;
    const XATTR_REPLACE: usize = 2;
    let setting = matches!(id, SYSCALL_SETXATTR | SYSCALL_LSETXATTR | SYSCALL_FSETXATTR);
    let removing = matches!(id, SYSCALL_REMOVEXATTR | SYSCALL_LREMOVEXATTR | SYSCALL_FREMOVEXATTR);
    let listing = matches!(id, SYSCALL_LISTXATTR | SYSCALL_LLISTXATTR | SYSCALL_FLISTXATTR);
    let flags = args[4];
    if setting {
        if flags > XATTR_REPLACE {
            return Err(SysError::EINVAL);
        }
        if args[3] > XATTR_SIZE_MAX {
            return Err(SysError::E2BIG);
        }
    }
    let task = current_task().unwrap();
    let identity = (task.euid(), task.egid());
    let name = if listing {
        Vec::new()
    } else {
        let mut vm = task.get_vm_space().lock();
        let name = UserPtrRaw::new(args[1] as *const u8).cstr_slice(&mut vm).map_err(|error| {
            if error == SysError::ENAMETOOLONG { SysError::ERANGE } else { error }
        })?;
        let name = name.to_ref();
        if name.is_empty() || name.len() > XATTR_NAME_MAX {
            return Err(SysError::ERANGE);
        }
        if !name.starts_with(b"user.") || name.len() == b"user.".len() {
            return Err(SysError::EOPNOTSUPP);
        }
        name.to_vec()
    };

    let dentry = match id {
        SYSCALL_FSETXATTR | SYSCALL_FGETXATTR | SYSCALL_FLISTXATTR | SYSCALL_FREMOVEXATTR => {
            task.with_fd_table(|table| table.get_file(args[0]))?.dentry().ok_or(SysError::EOPNOTSUPP)?
        }
        _ => {
            if args[0] == 0 {
                return Err(SysError::EFAULT);
            }
            let path = user_path_to_string(UserPtrRaw::new(args[0] as *const u8), &mut task.get_vm_space().lock())?;
            let no_follow = matches!(id, SYSCALL_LSETXATTR | SYSCALL_LGETXATTR | SYSCALL_LLISTXATTR | SYSCALL_LREMOVEXATTR);
            resolve_search_path(&task, AtFlags::AT_FDCWD.bits() as isize, &path, no_follow, identity)?
        }
    };
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    let tmp = inode.downcast_ref::<TmpInode>().ok_or(SysError::EOPNOTSUPP)?;
    let metadata = inode.inode_inner();
    let mode = metadata.mode();
    if !matches!(mode.get_type(), InodeMode::DIR | InodeMode::FILE) {
        return if listing { Ok(0) } else if setting || removing { Err(SysError::EPERM) } else { Err(SysError::ENODATA) };
    }
    if setting || removing {
        if mode.get_type() == InodeMode::DIR && mode.bits() & 0o1000 != 0
            && identity.0 != 0 && identity.0 as u32 != metadata.uid()
        {
            return Err(SysError::EPERM);
        }
        check_mode(inode.as_ref(), identity, W_OK)?;
    } else if !listing {
        check_mode(inode.as_ref(), identity, R_OK)?;
    }

    if setting {
        let mut value = Vec::new();
        if args[3] != 0 {
            let mut vm = task.get_vm_space().lock();
            let buf = UserSliceRaw::new(args[2] as *const u8, args[3])
                .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
            value.try_reserve_exact(args[3]).map_err(|_| SysError::ENOMEM)?;
            value.extend_from_slice(buf.to_ref());
        }
        let mut attrs = tmp.user_xattrs.lock();
        match (attrs.get(&name), flags) {
            (Some(_), XATTR_CREATE) => return Err(SysError::EEXIST),
            (None, XATTR_REPLACE) => return Err(SysError::ENODATA),
            _ => {}
        }
        let used: usize = attrs.iter().filter(|(key, _)| **key != name)
            .map(|(key, existing)| key.len() + 1 + existing.len()).sum();
        if used + name.len() + 1 + value.len() > 2 * XATTR_SIZE_MAX {
            return Err(SysError::ENOSPC);
        }
        attrs.insert(name, value);
        return Ok(0);
    }
    if removing {
        tmp.user_xattrs.lock().remove(&name).ok_or(SysError::ENODATA)?;
        return Ok(0);
    }

    let attrs = tmp.user_xattrs.lock();
    let (ptr, size) = if listing { (args[1], args[2]) } else { (args[2], args[3]) };
    let bytes = if listing {
        let length: usize = attrs.keys().map(|key| key.len() + 1).sum();
        if length > XATTR_SIZE_MAX {
            return Err(SysError::E2BIG);
        }
        let mut names = Vec::new();
        names.try_reserve_exact(length).map_err(|_| SysError::ENOMEM)?;
        for key in attrs.keys() {
            names.extend_from_slice(key);
            names.push(0);
        }
        names
    } else {
        attrs.get(&name).ok_or(SysError::ENODATA)?.clone()
    };
    drop(attrs);
    if size != 0 && !bytes.is_empty() {
        if size < bytes.len() {
            return Err(SysError::ERANGE);
        }
        let mut vm = task.get_vm_space().lock();
        UserSliceRaw::new(ptr as *mut u8, bytes.len()).ensure_write(&mut vm)
            .ok_or(SysError::EFAULT)?.to_mut().copy_from_slice(&bytes);
    }
    Ok(bytes.len() as isize)
}

/// Search the actual directory components before processing '..' or following a link.
fn resolve_search_path(
    task: &Arc<TaskControlBlock>,
    dirfd: isize,
    path: &str,
    no_follow: bool,
    identity: (i32, i32),
) -> Result<Arc<dyn Dentry>, SysError> {
    if path.is_empty() {
        return Err(SysError::ENOENT);
    }
    let root = global_find_dentry("/")?;
    let mut dir = if path.starts_with('/') {
        root.clone()
    } else if dirfd == AtFlags::AT_FDCWD.bits() as isize {
        task.cwd()
    } else {
        task.with_fd_table(|table| table.get_file(dirfd as usize))?.dentry().ok_or(SysError::ENOTDIR)?
    };
    let mut pending: VecDeque<String> = path.split('/').filter(|part| !part.is_empty()).map(String::from).collect();
    if path.ends_with('/') {
        pending.push_back(String::from("."));
    }
    let mut links = 0;
    while let Some(component) = pending.pop_front() {
        let inode = dir.inode().ok_or(SysError::ENOENT)?;
        if inode.inode_type() != InodeMode::DIR {
            return Err(SysError::ENOTDIR);
        }
        check_mode(inode.as_ref(), identity, X_OK)?;
        match component.as_str() {
            "." => continue,
            ".." => {
                dir = dir.parent().unwrap_or_else(|| root.clone());
                continue;
            }
            _ => {}
        }
        if component.len() > 255 {
            return Err(SysError::ENAMETOOLONG);
        }
        let entry = dir.clone().walk(&component)?;
        if entry.is_negative() {
            return Err(SysError::ENOENT);
        }
        let inode = entry.inode().ok_or(SysError::ENOENT)?;
        if inode.inode_type() != InodeMode::LINK || (pending.is_empty() && no_follow) {
            dir = entry;
            continue;
        }
        links += 1;
        if links > 40 {
            return Err(SysError::ELOOP);
        }
        let target = inode.readlink()?;
        if target.is_empty() {
            return Err(SysError::ENOENT);
        }
        if target.starts_with('/') {
            dir = root.clone();
        }
        if target.ends_with('/') {
            pending.push_front(String::from("."));
        }
        for part in target.rsplit('/').filter(|part| !part.is_empty()) {
            pending.push_front(String::from(part));
        }
    }
    Ok(dir)
}

/// rename() renames a file, moving it between directories if
/// required.  Any other hard links to the file (as created using
/// link(2)) are unaffected.  Open file descriptors for oldpath are
/// also unaffected.
/// renameat2() has an additional flags argument.  A renameat2() call
/// with a zero flags argument is equivalent to renameat().
pub fn sys_renameat2(old_dirfd: isize, old_path: *const u8, new_dirfd: isize, new_path: *const u8, flags: i32) -> Result<isize, SysError> {
    let task = current_task().unwrap().clone();
    let flags = RenameFlags::from_bits(flags).ok_or(SysError::EINVAL)?;

    let old_dentry = at_helper(task.clone(), old_dirfd, old_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    let new_dentry = at_helper(task.clone(), new_dirfd, new_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;

    let old_path = user_path_to_string(UserPtrRaw::new(old_path), &mut task.vm_space.lock())?;
    let new_path = user_path_to_string(UserPtrRaw::new(new_path), &mut task.vm_space.lock())?;
    log::debug!(" rename {} -> {}, using flags {:?}", old_path, new_path, flags);

    if flags.contains(RenameFlags::RENAME_EXCHANGE)
            && (flags.contains(RenameFlags::RENAME_NOREPLACE)
                || flags.contains(RenameFlags::RENAME_WHITEOUT))
    {
        return Err(SysError::EINVAL);
    }
    // the new dentry can not be the descendant of the old dentry
    let mut parent_opt = new_dentry.parent();
    while let Some(parent) = parent_opt {
        if Arc::ptr_eq(&parent, &old_dentry) {
            return Err(SysError::EINVAL);
        }
        parent_opt = parent.parent();
    }

    if new_dentry.state() == DentryState::NEGATIVE && flags.contains(RenameFlags::RENAME_EXCHANGE) {
        return Err(SysError::ENOENT);
    } else if flags.contains(RenameFlags::RENAME_NOREPLACE) {
        return Err(SysError::EEXIST);
    }

    let old_inode = old_dentry.inode().ok_or(SysError::ENOENT)?;
    let new_inode = new_dentry.inode();
    log::debug!("old inode size {}", old_inode.getattr().st_size);
    old_inode.rename(&new_dentry.path(), new_inode)?;
    new_dentry.set_inode(old_inode.clone());
    let parent = new_dentry.parent().ok_or(SysError::EBUSY)?;
    parent.add_child(new_dentry.clone());

    log::debug!("old dentry {}, old inode size {}; new dentry {}, new inode size {}", old_dentry.path(), old_inode.getattr().st_size, new_dentry.path(), new_dentry.inode().map(|i| i.getattr().st_size).unwrap_or(0));

    // warning: due to lwext4 unsupport for RENAME_EXCHANGE
    if flags.contains(RenameFlags::RENAME_EXCHANGE) {
        if let Some(inode) = new_dentry.inode() {
            old_dentry.set_inode(inode);
        }
    } else {
        old_dentry.clear_inode();
    }
    Ok(0)
}

/// syscall: ftruncate
pub fn sys_ftruncate(fildes: usize, length: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    if (length as isize) < 0 {
        return Err(SysError::EINVAL)
    }
    log::info!("[sys_ftruncate] fd {} truncate size to {}", fildes, length);
    let file = task.with_fd_table(|f| f.get_file(fildes))?;
    let dentry = file.dentry().ok_or(SysError::EINVAL)?;
    dentry.inode().ok_or(SysError::EINVAL)?.truncate(length)?;
    Ok(0)
}

pub fn sys_truncate(pathname: *const u8, length: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
        UserPtrRaw::new(pathname),
        &mut task.get_vm_space().lock()
    )?;
    if path == "" {
        return Err(SysError::ENOENT);
    }
    let dentry = at_helper1(task, -100, &path, AtFlags::empty())?;
    log::info!("[sys_truncate] {}({}) truncate size to {}", path, dentry.path(), length);
    if (length as isize) < 0 {
        return Err(SysError::E2BIG)
    }
    let inode = dentry.inode().ok_or(SysError::EINVAL)?;
    inode.inode_type().is_dir_err()?;
    inode.truncate(length)?;
    Ok(0)
}


/// Flush supported regular files/directories, propagating invalid FD and I/O errors.
pub fn sys_fsync(fd: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let inode = file.inode()?;
    let kind = inode.inode_type();
    if kind != InodeMode::FILE && kind != InodeMode::DIR {
        return Err(SysError::EINVAL);
    }
    inode.sync()?;
    Ok(0)
}

pub fn sys_fdatasync(fd: usize) -> SysResult {
    // Flushing metadata as well is a conservative superset of fdatasync.
    sys_fsync(fd)
}

/// readahead: readahead() initiates readahead on a file so that subsequent reads
// from that file will be satisfied from the cache
pub fn sys_readahead(fd: usize, _offset: usize, _count: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|f| f.get_file(fd))?;
    let dentry = file.dentry().ok_or(SysError::ENOENT)?;
    if dentry.inode().is_none() {
        return Err(SysError::EINVAL);
    }
    let inode = dentry.inode().unwrap();
    if inode.inode_type() != InodeMode::FILE {
        return Err(SysError::EINVAL);
    }
    Ok(0)
}


/// at helper:
/// since many "xxxat" type file system syscalls will use the same logic of getting dentry,
/// we need to write a helper function to reduce code duplication
/// warning: for supporting more "at" syscall, emptry path is allowed here,
/// caller should check the path before calling at_helper if it doesnt expect empty path
pub fn at_helper(task: Arc<TaskControlBlock>, dirfd: isize, pathname: *const u8, flags: AtFlags) -> Result<Arc<dyn Dentry>, SysError> {
    if pathname.is_null() && !flags.contains(AtFlags::AT_EMPTY_PATH) {
        return Err(SysError::EFAULT);
    }
    let path = user_path_to_string(
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
    )?;
    at_helper1(task, dirfd, &path, flags)
}

pub fn at_helper1(task: Arc<TaskControlBlock>, dirfd: isize, path: &str, flags: AtFlags) -> Result<Arc<dyn Dentry>, SysError> {
    let dentry = if path != "" {
        if path.starts_with("/") {
            let fpath = rel_path_to_abs(path, &"").ok_or(SysError::ENOENT)?;
            // println!("fpath: {}", fpath);
            global_find_dentry(&fpath)?
        } else {
            // getting full path (absolute path)
            let mut rel_path = path.to_string();
            let mut parent_dentry = if dirfd as i32 == AtFlags::AT_FDCWD.bits() {
                // look up in the current dentry
                task.with_cwd(|d| d.clone())
            } else {
                // look up in the current task's fd table
                // which the inode fd points to should be a dir
                let dir = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
                dir.dentry().ok_or(SysError::ENOTDIR)?
            };
            if parent_dentry.is_negative() {
                return Err(SysError::ENOENT)
            }

            // resolve ../ to get final parent
            // Symbolic links may contain ..  path components, which (if used at
            // the start of the link) refer to the parent directories of that in
            // which the link resides.
            let mut cnt = 0usize;
            while rel_path.starts_with("../") {
                log::debug!("before resolve parent {}, rel_path {}", parent_dentry.path(), rel_path);
                if cnt > 0 {
                    if let Some(p) = parent_dentry.parent() {
                        parent_dentry = p;
                    }
                }
                rel_path = rel_path.trim_start_matches("..").to_string();
                rel_path = rel_path.trim_start_matches("/").to_string();
                cnt += 1;
                if cnt >= 40 {
                    warn!("should not have so many ../, may occur some error");
                    return Err(SysError::ELOOP);
                }
                log::debug!("finish resolve parent {}, rel_path {}", parent_dentry.path(), rel_path);
            }

            let fpath = rel_path_to_abs(&parent_dentry.path(), &rel_path).ok_or(SysError::ENOENT)?;
            log::debug!("ffpath: {}", fpath);
            global_find_dentry(&fpath)?
        }
    } else {
        if !flags.contains(AtFlags::AT_EMPTY_PATH) {
            return Err(SysError::ENOENT);
        }
        if dirfd as i32 == AtFlags::AT_FDCWD.bits() {
            task.with_cwd(|d| d.clone())
        } else {
            let file = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
            file.dentry().ok_or(SysError::EBADF)?
        }
    };

    if flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(dentry)
    } else {
        let dentry = dentry.follow(task, dirfd, flags)?;
        Ok(dentry)
    }
}


/// umask() sets the calling process's file mode creation mask (umask) to
/// mask & 0777 
pub fn sys_umask(mask: i32) -> SysResult {
    let task = current_task().unwrap();
    let previous = core::mem::replace(&mut *task.umask.lock(), mask as u32 & 0o777);
    Ok(previous as isize)
}

fn creation_mode(task: &TaskControlBlock, mode: u32, kind: InodeMode) -> InodeMode {
    kind | InodeMode::from_bits_truncate(mode & 0o7777 & !*task.umask.lock())
}

pub fn sys_fadvise(fd: usize, _offset: usize, _len: usize, advice: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let inode = file.inode()?;
    match advice {
        0..=5 => {}
        _ => return Err(SysError::EINVAL) 
    }
    if inode.inode_type() == InodeMode::FIFO {
        return Err(SysError::ESPIPE);
    }
    Ok(0)
}
