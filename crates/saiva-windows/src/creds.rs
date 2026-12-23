#![cfg(windows)]

use saiva_core::{CoreError, CredentialStore};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};

pub struct WindowsCredentials;

impl CredentialStore for WindowsCredentials {
    fn get(&self, name: &str) -> Result<Option<String>, CoreError> {
        if let Ok(val) = std::env::var(name) {
            if !val.is_empty() {
                return Ok(Some(val));
            }
        }
        unsafe {
            let target = wide(name);
            let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
            if CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred).is_err() {
                return Ok(None);
            }
            let c = &*cred;
            let slice = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let secret = String::from_utf8_lossy(slice).into_owned();
            CredFree(cred.cast());
            Ok(Some(secret))
        }
    }

    fn set(&mut self, name: &str, secret: &str) -> Result<(), CoreError> {
        unsafe {
            let mut target = wide(name);
            let mut blob = secret.as_bytes().to_vec();
            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target.as_mut_ptr()),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            let result = CredWriteW(&cred, 0).map_err(|e| CoreError::Backend(e.to_string()));
            blob.fill(0);
            result?;
        }
        Ok(())
    }

    fn delete(&mut self, name: &str) -> Result<(), CoreError> {
        unsafe {
            let target = wide(name);
            let _ = CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None);
        }
        Ok(())
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
