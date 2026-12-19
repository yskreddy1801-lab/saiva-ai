use std::path::PathBuf;

pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("SAIVA_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
        PathBuf::from(base).join("SaiVa")
    }
    #[cfg(not(windows))]
    {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            return PathBuf::from(dir).join("saiva");
        }
        let uid = unsafe { libc_uid() };
        PathBuf::from(format!("/tmp/saiva-{uid}"))
    }
}

pub fn lock_path() -> PathBuf {
    runtime_dir().join("runtime.lock")
}

pub fn endpoint() -> String {
    #[cfg(windows)]
    {
        if let Ok(dir) = std::env::var("SAIVA_RUNTIME_DIR") {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for b in dir.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            return format!(r"\\.\pipe\saiva-{hash:016x}");
        }
        r"\\.\pipe\saiva".into()
    }
    #[cfg(not(windows))]
    {
        runtime_dir()
            .join("saiva.sock")
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(not(windows))]
unsafe fn libc_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}
