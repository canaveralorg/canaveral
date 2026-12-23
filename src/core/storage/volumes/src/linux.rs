use crate::{disk::Root, Error};
use linux_raw_sys::loop_device as loopdev;
use rustix::fs::{self, Mode, OFlags};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, BorrowedFd},
    path::Path,
};

/// Open an existing, absolute mount root through trusted ancestors.
pub fn open_mount_root(path: &Path) -> Result<File, Error> {
    Ok(Root::open(path)?.directory)
}

/// Bind a Linux loop device to the original locked disk description. The
/// mount keeps the lock if its owner dies before unmounting.
pub fn loop_device(disk: BorrowedFd<'_>) -> io::Result<File> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let control = fs::open("/dev/loop-control", flags, Mode::empty())?;
    for _ in 0..8 {
        // LOOP_CONFIGURE atomically binds the same open file description.
        // Autoclear releases it once the mount and loop FD are both gone.
        // SAFETY: LOOP_CTL_GET_FREE on loop-control takes no input buffer.
        let number = unsafe { libc::ioctl(control.as_raw_fd(), loopdev::LOOP_CTL_GET_FREE as _) };
        if number < 0 {
            return Err(io::Error::last_os_error());
        }
        let device = fs::open(format!("/dev/loop{number}"), flags, Mode::empty())?;
        // SAFETY: The kernel ABI struct contains only integers and byte arrays.
        let mut config: loopdev::loop_config = unsafe { std::mem::zeroed() };
        config.fd = disk.as_raw_fd() as u32;
        config.info.lo_flags = loopdev::LO_FLAGS_AUTOCLEAR as u32;
        // SAFETY: LOOP_CONFIGURE reads one initialized loop_config for this FD.
        if unsafe { libc::ioctl(device.as_raw_fd(), loopdev::LOOP_CONFIGURE as _, &config) } == 0 {
            return Ok(device.into());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EBUSY) {
            return Err(error);
        }
    }
    Err(io::Error::from_raw_os_error(libc::EBUSY))
}
