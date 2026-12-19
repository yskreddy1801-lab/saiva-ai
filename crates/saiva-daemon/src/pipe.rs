#![cfg(windows)]

use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::time::Duration;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};

use crate::error::DaemonError;

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit_handle: i32,
}

pub struct PipeListener {
    endpoint: String,
    sddl: String,
    next: NamedPipeServer,
}

impl PipeListener {
    pub fn bind(endpoint: &str) -> Result<Self, DaemonError> {
        let user = current_user_sid()?;
        let sddl = format!("O:{user}D:P(A;;GA;;;{user})");
        let next = create_server(endpoint, &sddl, true)?;
        Ok(Self {
            endpoint: endpoint.to_string(),
            sddl,
            next,
        })
    }

    pub async fn accept(&mut self) -> Result<NamedPipeServer, DaemonError> {
        self.next
            .connect()
            .await
            .map_err(|e| DaemonError::Ipc(e.to_string()))?;
        let connected = std::mem::replace(
            &mut self.next,
            create_server(&self.endpoint, &self.sddl, false)?,
        );
        Ok(connected)
    }
}

fn create_server(endpoint: &str, sddl: &str, first: bool) -> Result<NamedPipeServer, DaemonError> {
    let mut wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut descriptor: *mut c_void = null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_mut_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(DaemonError::Ipc("SDDL conversion failed".into()));
        }
        let mut attrs = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor,
            inherit_handle: 0,
        };
        let server = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                endpoint,
                (&mut attrs as *mut SecurityAttributes).cast(),
            )
            .map_err(|e| DaemonError::Ipc(e.to_string()))?;
        let _ = LocalFree(Some(HLOCAL(descriptor)));
        Ok(server)
    }
}

pub async fn connect(endpoint: &str) -> Result<NamedPipeClient, DaemonError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match ClientOptions::new().open(endpoint) {
            Ok(pipe) => {
                check_owner(&pipe)?;
                return Ok(pipe);
            }
            Err(e) if e.raw_os_error() == Some(231) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => return Err(DaemonError::Ipc(e.to_string())),
        }
    }
}

fn current_user_sid() -> Result<String, DaemonError> {
    with_user_sid(|sid| unsafe {
        let mut text: *mut u16 = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(DaemonError::Ipc("ConvertSidToStringSid failed".into()));
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(text, len);
        let sid = String::from_utf16_lossy(slice);
        let _ = LocalFree(Some(HLOCAL(text.cast())));
        Ok(sid)
    })
}

fn check_owner(pipe: &NamedPipeClient) -> Result<(), DaemonError> {
    with_user_sid(|sid| unsafe {
        let mut owner: *mut c_void = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        let err = GetSecurityInfo(
            pipe.as_raw_handle(),
            6,
            1,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if err != 0 {
            return Err(DaemonError::Ipc("GetSecurityInfo failed".into()));
        }
        let same = !owner.is_null() && EqualSid(owner, sid) != 0;
        let _ = LocalFree(Some(HLOCAL(descriptor)));
        if !same {
            return Err(DaemonError::Ipc("named pipe owner mismatch".into()));
        }
        Ok(())
    })
}

fn with_user_sid<T>(
    f: impl FnOnce(*mut c_void) -> Result<T, DaemonError>,
) -> Result<T, DaemonError> {
    const TOKEN_USER: i32 = 1;
    const PROCESS_TOKEN: HANDLE = HANDLE(-4isize as _);
    let mut data = [0usize; 16];
    let mut used = 0u32;
    unsafe {
        if GetTokenInformation(
            PROCESS_TOKEN,
            TOKEN_USER,
            data.as_mut_ptr().cast(),
            std::mem::size_of_val(&data) as u32,
            &mut used,
        ) == 0
        {
            return Err(DaemonError::Ipc(io::Error::last_os_error().to_string()));
        }
        f(*data.as_ptr().cast::<*mut c_void>())
    }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetTokenInformation(
        token: HANDLE,
        class: i32,
        data: *mut c_void,
        size: u32,
        used: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn GetSecurityInfo(
        handle: *mut c_void,
        kind: i32,
        info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn EqualSid(a: *mut c_void, b: *mut c_void) -> i32;
}
