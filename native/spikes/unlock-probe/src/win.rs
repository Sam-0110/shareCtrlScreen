//! Small Win32 helpers shared by the roles: owned handles, the input desktop,
//! the session's lock state, precise timestamps and the OS build.
//!
//! ## References
//! - OpenInputDesktop: <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop>
//! - OpenDesktopW: <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-opendesktopw>
//! - SetThreadDesktop ("fails if the calling thread has any windows or hooks on
//!   its current desktop"): <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setthreaddesktop>
//! - CloseDesktop ("will fail if any thread in the calling process is using the
//!   specified desktop handle"): <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-closedesktop>
//! - GetUserObjectInformationW, UOI_NAME: <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getuserobjectinformationw>
//! - WTSQuerySessionInformationW with WTSSessionInfoEx; WTSINFOEX_LEVEL1_W
//!   `SessionFlags`: WTS_SESSIONSTATE_LOCK 0, WTS_SESSIONSTATE_UNLOCK 1,
//!   WTS_SESSIONSTATE_UNKNOWN 0xFFFFFFFF (reversed on Windows 7, which the
//!   product does not support): <https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/ns-wtsapi32-wtsinfoex_level1_w>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw>
//! - GetSystemTimePreciseAsFileTime: <https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemtimepreciseasfiletime>
//! - RegGetValueW: <https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-reggetvaluew>

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, SYSTEMTIME};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
    WTS_CURRENT_SERVER_HANDLE,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenDesktopW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Time::FileTimeToSystemTime;

/// NUL-terminated UTF-16 for `PCWSTR`/`PWSTR`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A kernel handle closed on drop.
pub struct OwnedHandle(pub HANDLE);

// SAFETY: a kernel handle is process-wide and usable from any thread.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: our handle, closed exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Every access right a desktop has (`DESKTOP_*` 0x0001–0x0100): enough to
/// attach a thread, duplicate, inject and read the name.
const DESKTOP_ALL: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x01FF);
/// `DESKTOP_READOBJECTS`: enough to read the name.
const DESKTOP_READ: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x0001);

/// A desktop handle closed on drop.
pub struct Desktop(HDESK);

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once. It fails (harmlessly) only if a thread
        // of this process still uses it, which `ThreadDesktop` rules out.
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

impl Desktop {
    pub fn name(&self) -> String {
        object_name(self.0).unwrap_or_else(|| "<unnamed>".to_owned())
    }
}

/// The name of the desktop that has input now (`Default`, `Winlogon`,
/// `Screen-saver`, …).
pub fn input_desktop_name() -> windows::core::Result<String> {
    // SAFETY: plain open; the handle is owned by `Desktop`.
    let h = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READ)? };
    Ok(Desktop(h).name())
}

/// Which desktop the calling thread is attached to, owning the handle that
/// keeps the attachment valid. INVARIANT: the handle of the desktop the thread
/// is on is closed only after the thread has moved to another one, because
/// `CloseDesktop` refuses a handle a thread of this process is using.
#[derive(Default)]
pub struct ThreadDesktop {
    current: Option<Desktop>,
}

impl ThreadDesktop {
    pub fn current_name(&self) -> Option<String> {
        self.current.as_ref().map(Desktop::name)
    }

    /// Attach the calling thread to the input desktop if it is not already on
    /// it. Returns the name, and whether the thread moved.
    pub fn follow_input(&mut self) -> windows::core::Result<(String, bool)> {
        // SAFETY: plain open; the handle is owned by `Desktop`.
        let h = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ALL)? };
        let new = Desktop(h);
        let name = new.name();
        if self.current_name().as_deref() == Some(name.as_str()) {
            return Ok((name, false));
        }
        self.attach(new)?;
        Ok((name, true))
    }

    /// Attach the calling thread to the desktop called `name` in this process's
    /// window station, whether or not it has input.
    pub fn attach_named(&mut self, name: &str) -> windows::core::Result<()> {
        let w = wide(name);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        let h = unsafe {
            OpenDesktopW(
                PCWSTR(w.as_ptr()),
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ALL.0,
            )?
        };
        self.attach(Desktop(h))
    }

    fn attach(&mut self, new: Desktop) -> windows::core::Result<()> {
        // SAFETY: a valid desktop handle; on failure `new` is dropped (closed)
        // and the thread stays where it was.
        unsafe { SetThreadDesktop(new.0)? };
        // The thread has left the previous desktop, so its handle may close now.
        self.current = Some(new);
        Ok(())
    }
}

fn object_name(h: HDESK) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: the buffer's size is given in bytes; `needed` is an out param.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(h.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
    }
    .ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// The session's lock state as `WTSINFOEX_LEVEL1_W::SessionFlags` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockState {
    Locked,
    Unlocked,
    /// `WTS_SESSIONSTATE_UNKNOWN`, or a value the documentation does not list.
    Unknown(i32),
    /// The query itself failed (documented when Remote Desktop Services is not
    /// running).
    QueryFailed(String),
}

impl std::fmt::Display for LockState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockState::Locked => f.write_str("locked"),
            LockState::Unlocked => f.write_str("unlocked"),
            LockState::Unknown(v) => write!(f, "unknown ({v:#x})"),
            LockState::QueryFailed(e) => write!(f, "query failed ({e})"),
        }
    }
}

pub fn lock_state(session: u32) -> LockState {
    let mut buf = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: out params initialised; the buffer is freed below with
    // WTSFreeMemory as the documentation requires.
    let r = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
    };
    if let Err(e) = r {
        return LockState::QueryFailed(e.to_string());
    }
    let state = if buf.is_null() || (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
        LockState::QueryFailed(format!("short answer ({bytes} bytes)"))
    } else {
        // SAFETY: the buffer holds a whole WTSINFOEXW (checked above); level 1
        // is the only level the API defines.
        let flags = unsafe {
            let info = &*(buf.0 as *const WTSINFOEXW);
            info.Data.WTSInfoExLevel1.SessionFlags
        };
        match flags {
            0 => LockState::Locked,
            1 => LockState::Unlocked,
            other => LockState::Unknown(other),
        }
    };
    if !buf.is_null() {
        // SAFETY: allocated by WTSQuerySessionInformationW.
        unsafe { WTSFreeMemory(buf.0.cast()) };
    }
    state
}

/// The session this process runs in.
pub fn own_session() -> Option<u32> {
    let mut id = 0u32;
    // SAFETY: out param initialised.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.ok()?;
    Some(id)
}

/// The current UTC time to the microsecond, e.g. `2026-12-09 10:11:12.345678Z`.
/// Every role stamps its lines with this clock so the service's events and the
/// agent's desktop switches can be ordered across the two logs (U3.0 item 5).
pub fn stamp() -> String {
    // SAFETY: no arguments.
    let ft: FILETIME = unsafe { GetSystemTimePreciseAsFileTime() };
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    let mut st = SYSTEMTIME::default();
    // SAFETY: valid in and out params.
    if unsafe { FileTimeToSystemTime(&ft, &mut st) }.is_err() {
        return format!("filetime {ticks}");
    }
    let micros = (ticks / 10) % 1_000_000;
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}Z",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, micros
    )
}

/// Product name, display version, build and update revision, from
/// `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`. U3.0 item 1 depends on
/// which monthly update the machine has, so every log starts with it.
pub fn os_version() -> String {
    let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let text = |name: &str| reg_string(key, name).unwrap_or_else(|| "?".to_owned());
    let ubr = reg_dword(key, "UBR").map_or_else(|| "?".to_owned(), |v| v.to_string());
    format!(
        "{} {} (build {}.{})",
        text("ProductName"),
        text("DisplayVersion"),
        text("CurrentBuildNumber"),
        ubr
    )
}

fn reg_string(key: &str, name: &str) -> Option<String> {
    let (k, n) = (wide(key), wide(name));
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: NUL-terminated names; the buffer's size is given in bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn reg_dword(key: &str, name: &str) -> Option<u32> {
    let (k, n) = (wide(key), wide(name));
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: NUL-terminated names; a 4-byte buffer for a REG_DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(value)
}
