//! U3.0 item 6: what the host can learn about the server of a pipe it opened
//! (plans/10a §3.4). The agent serves a pipe that only says hello; the agent
//! itself and the user's `pipe-client` open it as the host would and report
//! `GetNamedPipeServerSessionId`, `GetNamedPipeServerProcessId` and the pipe's
//! owner on the **client** handle.
//!
//! ## References
//! - CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS: <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipew>
//! - GetNamedPipeServerSessionId (documented for a handle "created by the
//!   CreateNamedPipe function"; whether a client handle works is the question):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserversessionid>
//! - GetNamedPipeServerProcessId: <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid>
//! - GetSecurityInfo (needs READ_CONTROL on the handle): <https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo>
//! - Named pipe security (the default DACL grants read access to Everyone):
//!   <https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights>

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_PIPE_CONNECTED, GENERIC_READ, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    GetNamedPipeServerSessionId, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::log;
use crate::win::{wide, OwnedHandle};

pub const PIPE_NAME: &str = r"\\.\pipe\ShareCtrlScreenUnlockProbe";

/// Create one instance of the agent's pipe (default security).
pub fn create_instance() -> Result<OwnedHandle, String> {
    let name = wide(PIPE_NAME);
    // SAFETY: NUL-terminated name; the handle is owned by `OwnedHandle`.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            512,
            512,
            0,
            None,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(format!(
            "CreateNamedPipeW: {}",
            windows::core::Error::from_thread()
        ));
    }
    Ok(OwnedHandle(h))
}

/// Serve hello to every client, one at a time, starting with `first`, for the
/// life of the agent.
pub fn serve(first: OwnedHandle, greeting: String) {
    let mut instance = first;
    loop {
        // SAFETY: a pipe instance we own; a synchronous connect.
        let connected = match unsafe { ConnectNamedPipe(instance.0, None) } {
            Ok(()) => true,
            Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
        };
        if connected {
            let mut written = 0u32;
            // SAFETY: a connected instance; the buffer outlives the call.
            let _ = unsafe {
                WriteFile(
                    instance.0,
                    Some(greeting.as_bytes()),
                    Some(&mut written),
                    None,
                )
            };
            // SAFETY: as above.
            let _ = unsafe { FlushFileBuffers(instance.0) };
            // SAFETY: as above.
            let _ = unsafe { DisconnectNamedPipe(instance.0) };
        }
        instance = match create_instance() {
            Ok(i) => i,
            Err(e) => {
                log!("pipe: {e}; the pipe test is over");
                return;
            }
        };
    }
}

/// Open the pipe as a client and describe its server. Used by the agent on
/// itself and by `pipe-client` from the user's session.
pub fn inspect() -> Result<String, String> {
    let name = wide(PIPE_NAME);
    // SAFETY: NUL-terminated name; GENERIC_READ includes READ_CONTROL, which
    // GetSecurityInfo needs. Owned by `OwnedHandle`.
    let h = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|e| format!("cannot open {PIPE_NAME} ({e}); is the probe running?"))?;
    let h = OwnedHandle(h);

    let mut out = String::new();
    let mut session = 0u32;
    // SAFETY: a client handle; out param initialised.
    match unsafe { GetNamedPipeServerSessionId(h.0, &mut session) } {
        Ok(()) => out.push_str(&format!(
            "GetNamedPipeServerSessionId on the client handle: ok, session {session}\n"
        )),
        Err(e) => out.push_str(&format!(
            "GetNamedPipeServerSessionId on the client handle: failed: {e}\n"
        )),
    }
    let mut pid = 0u32;
    // SAFETY: as above.
    match unsafe { GetNamedPipeServerProcessId(h.0, &mut pid) } {
        Ok(()) => out.push_str(&format!(
            "GetNamedPipeServerProcessId on the client handle: ok, pid {pid}\n"
        )),
        Err(e) => out.push_str(&format!(
            "GetNamedPipeServerProcessId on the client handle: failed: {e}\n"
        )),
    }
    out.push_str(&format!("pipe owner: {}\n", owner(&h)));

    let mut buf = [0u8; 512];
    let mut read = 0u32;
    // SAFETY: a connected client handle; the buffer outlives the call.
    match unsafe { ReadFile(h.0, Some(&mut buf), Some(&mut read), None) } {
        Ok(()) => out.push_str(&format!(
            "server says: {}",
            String::from_utf8_lossy(&buf[..read as usize]).trim_end()
        )),
        Err(e) => out.push_str(&format!("reading the greeting failed: {e}")),
    }
    Ok(out)
}

fn owner(h: &OwnedHandle) -> String {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a handle with READ_CONTROL; `owner` points into `sd`, freed below.
    let r = unsafe {
        GetSecurityInfo(
            h.0,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    if r.is_err() {
        return format!(
            "GetSecurityInfo failed: {}",
            windows::core::Error::from(r.to_hresult())
        );
    }
    let mut text = PWSTR::null();
    // SAFETY: `owner` is a valid SID inside `sd`; `text` is freed below.
    let s = match unsafe { ConvertSidToStringSidW(owner, &mut text) } {
        // SAFETY: a NUL-terminated string from ConvertSidToStringSidW.
        Ok(()) => unsafe { text.to_string() }.unwrap_or_else(|_| "<unreadable>".to_owned()),
        Err(e) => format!("ConvertSidToStringSidW failed: {e}"),
    };
    let known = match s.as_str() {
        "S-1-5-18" => " (LocalSystem)",
        "S-1-5-32-544" => " (BUILTIN\\Administrators)",
        _ => "",
    };
    // SAFETY: both were allocated with LocalAlloc by the calls above.
    unsafe {
        if !text.is_null() {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        if !sd.0.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
    }
    format!("{s}{known}")
}

/// `pipe-client`: run from the signed-in user's console.
pub fn client() -> Result<(), String> {
    let report = inspect()?;
    println!(
        "pipe-client in session {}:\n{report}",
        crate::win::own_session().map_or_else(|| "?".to_owned(), |s| s.to_string())
    );
    Ok(())
}
