use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::CoreError;

/// Exclusive single-writer lock. Only one daemon/session may own the desktop.
#[derive(Debug)]
pub struct DesktopClaim {
    path: PathBuf,
    file: File,
}

impl DesktopClaim {
    pub fn acquire(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        lock_exclusive(&file)?;
        file.set_len(0)
            .map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        writeln!(file, "{}", std::process::id()).map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        file.flush()
            .map_err(|e| CoreError::ClaimIo(e.to_string()))?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DesktopClaim {
    fn drop(&mut self) {
        let _ = unlock(&self.file);
    }
}

fn lock_exclusive(file: &File) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc_flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc != 0 {
            return Err(CoreError::ClaimBusy);
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_lock(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(())
    }
}

fn unlock(file: &File) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let _ = unsafe { libc_flock(file.as_raw_fd(), LOCK_UN) };
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_unlock(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(())
    }
}

#[cfg(unix)]
const LOCK_EX: i32 = 2;
#[cfg(unix)]
const LOCK_NB: i32 = 4;
#[cfg(unix)]
const LOCK_UN: i32 = 8;

#[cfg(unix)]
unsafe fn libc_flock(fd: i32, op: i32) -> i32 {
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    unsafe { flock(fd, op) }
}

#[cfg(windows)]
fn windows_lock(file: &File) -> Result<(), CoreError> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut core::ffi::c_void,
    }
    extern "system" {
        fn LockFileEx(
            file: *mut core::ffi::c_void,
            flags: u32,
            reserved: u32,
            lock_low: u32,
            lock_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        event: std::ptr::null_mut(),
    };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        Err(CoreError::ClaimBusy)
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn windows_unlock(file: &File) -> Result<(), CoreError> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut core::ffi::c_void,
    }
    extern "system" {
        fn UnlockFileEx(
            file: *mut core::ffi::c_void,
            reserved: u32,
            lock_low: u32,
            lock_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        event: std::ptr::null_mut(),
    };
    let _ = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut overlapped) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_claim_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.lock");
        let first = DesktopClaim::acquire(&path).unwrap();
        let second = DesktopClaim::acquire(&path);
        assert!(matches!(second, Err(CoreError::ClaimBusy)));
        drop(first);
        DesktopClaim::acquire(&path).unwrap();
    }
}
