//! useful utils for handling path

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use log::{info, warn};

use crate::mm::UserPtrRaw;
use crate::syscall::SysError;
use crate::utils::string;

use super::c_str_to_string;

/// translate a user space string to path
pub fn user_path_to_string(cpath: UserPtrRaw<u8>, vm: &mut crate::mm::vm::UserVmSpace ) -> Result<String, SysError> {
    if cpath.is_null() {
        return Err(SysError::EINVAL);
    }
    let slice = cpath.cstr_slice(vm)?;
    let path = slice.to_str().map_err(|_| SysError::EINVAL)?;
    Ok(path.to_string())
}

/// Zero-heap-allocation user path reader into a caller-provided stack buffer (falls back to heap if > 64B).
pub enum StackPath {
    Inline { buf: [u8; 64], len: usize },
    Heap(String),
}

impl StackPath {
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            StackPath::Inline { buf, len } => unsafe { core::str::from_utf8_unchecked(&buf[..*len]) },
            StackPath::Heap(s) => s.as_str(),
        }
    }
}

impl core::ops::Deref for StackPath {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

pub fn user_path_to_stack(cpath: UserPtrRaw<u8>, vm: &mut crate::mm::vm::UserVmSpace) -> Result<StackPath, SysError> {
    if cpath.is_null() {
        return Err(SysError::EINVAL);
    }
    let mut buf = [0u8; 64];
    if let Some(len) = cpath.short_cstr(vm, &mut buf)? {
        if !buf[..len].is_ascii() {
            core::str::from_utf8(&buf[..len]).map_err(|_| SysError::EINVAL)?;
        }
        return Ok(StackPath::Inline { buf, len });
    }
    let slice = cpath.cstr_slice(vm)?;
    let bytes = slice.to_ref();
    // Validate the actual snapshot consumed by StackPath::as_str.
    if bytes.len() <= 64 {
        buf[..bytes.len()].copy_from_slice(bytes);
        core::str::from_utf8(&buf[..bytes.len()]).map_err(|_| SysError::EINVAL)?;
        Ok(StackPath::Inline { buf, len: bytes.len() })
    } else {
        String::from_utf8(bytes.to_vec()).map(StackPath::Heap).map_err(|_| SysError::EINVAL)
    }
}

/// Zero-allocation basename extraction
#[inline]
pub fn path_basename(path: &str) -> Option<&str> {
    if path.is_empty() {
        None
    } else {
        path.trim_end_matches('/').rsplit('/').next()
    }
}

/// get the file name using the absolute path
/// for example: a/b/c -> c | /a/b/c/ -> c
pub fn abs_path_to_name(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    } else {
        let path = path.trim_end_matches('/');
        path.rsplit('/').next().map(|s| s.to_string())
    }
}

/// get the parent path using absolute path
/// for example: /a/b/c -> /a/b
pub fn abs_path_to_parent(path: &str) -> Option<String> {
    info!("path: {}", path);
    let path = path.trim_end_matches('/'); // 移除末尾的 `/`
    if let Some(pos) = path.rfind('/') {
        if pos == 0 {
            Some("/".to_string()) // at the root
        } else {
            Some(path[..pos].to_string()) // get the parent path
        }
    } else {
        None // invalid path: not absolute path
    }
}

/// use the parent path and the relative path
/// to generate the absolute path
/// parent path should be like: /a/b or /a/b/
/// rel path should be like: c ./c
// pub fn rel_path_to_abs(parent_path: &str, rel_path: &str) -> Option<String> {
//     if !parent_path.starts_with('/') {
//         log::error!("parent path should be absolute path!");
//         // return None;
//     }
//     // parent path
//     let mut abs_path = String::new();
//     if parent_path.len() == 1 {
//         // special case: '/'
//         abs_path.push_str(parent_path);
//     } else if parent_path.ends_with('/') {
//         abs_path.push_str(parent_path);
//     } else {
//         abs_path.push_str(parent_path);
//         abs_path.push('/');
//     }
//     // child path
//     let rel_path = rel_path.trim_start_matches("./");
//     if rel_path.is_empty() || rel_path == "." {
//         return Some(abs_path.trim_end_matches('/').to_string());
//     }
//     abs_path.push_str(rel_path);
//     Some(abs_path)
// }

pub fn rel_path_to_abs(parent_path: &str, rel_path: &str) -> Option<String> {
    if !parent_path.starts_with('/') {
        log::error!("parent path should be absolute path!");
    }
    let mut dirs: Vec<&str> = Vec::with_capacity(16);
    for dir in parent_path.split("/") {
        if dir == ".." {
            if dirs.is_empty() {
                log::error!("too many \"..\" in path");
                return None;
            }
            dirs.pop();
            dirs.pop();
        } else if dir != "" && dir != "." {
            dirs.push("/");
            dirs.push(dir);
        }
    }
    for dir in rel_path.split("/") {
        if dir == ".." {
            if dirs.is_empty() {
                log::error!("too many \"..\" in path");
                return None;
            }
            dirs.pop();
            dirs.pop();
        } else if dir != "" && dir != "." {
            dirs.push("/");
            dirs.push(dir);
        }
    }
    Some(dirs.iter().map(|s| *s).collect::<String>())
}
