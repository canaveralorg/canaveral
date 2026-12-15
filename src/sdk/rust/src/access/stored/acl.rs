//! Extended access control lists, which can grant others access that the
//! permission bits deny.
//!
//! On Linux, the permission bits of a private file give its group class
//! nothing, and that masks every named user and group of a POSIX ACL, so
//! only macOS needs a check.

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod darwin {
    use std::{
        ffi::{c_int, c_void},
        fs::File,
        io,
        os::fd::AsRawFd,
    };

    const ACL_TYPE_EXTENDED: c_int = 0x100;

    extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    /// Whether the file carries an extended ACL.
    pub fn extended(file: &File) -> io::Result<bool> {
        // SAFETY: the descriptor stays open while `file` is borrowed.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            // ENOENT: the file has no extended ACL.
            return match error.kind() {
                io::ErrorKind::NotFound => Ok(false),
                _ => Err(error),
            };
        }
        // SAFETY: `acl_get_fd_np` allocated the non-null ACL, and it is freed
        // once.
        if unsafe { acl_free(acl) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(true)
    }

    /// Remove every entry of the file's extended ACL.
    pub fn clear(file: &File) -> io::Result<()> {
        if !extended(file)? {
            return Ok(());
        }
        // SAFETY: `acl_init` returns an owned, empty ACL or null.
        let empty = unsafe { acl_init(0) };
        if empty.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is open and `empty` is a valid ACL.
        let set = unsafe { acl_set_fd_np(file.as_raw_fd(), empty, ACL_TYPE_EXTENDED) };
        let error = io::Error::last_os_error();
        // SAFETY: `empty` came from `acl_init` and is freed once.
        unsafe { acl_free(empty) };
        if set != 0 {
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(super) use darwin::{clear, extended};

#[cfg(not(target_os = "macos"))]
pub(super) fn extended(_: &std::fs::File) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn clear(_: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}
