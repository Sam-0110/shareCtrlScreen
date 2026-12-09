//! `service`: the throwaway LocalSystem service.
//!
//! It logs every session-change event the SCM sends, stamped in the control
//! handler itself (U3.0 item 5 compares these stamps with the agent's desktop
//! switches), and keeps one agent running in the console session, launched as
//! plans/10a §3.7 specifies for the real agent: the service's own token
//! duplicated as a primary token with its session id set to the console
//! session, the process created suspended on `winsta0\default`, put in a fresh
//! job object that kills it when the job handle closes (U3.0 item 7), resumed.
//!
//! ## References
//! - HandlerEx (no blocking in the handler; SERVICE_CONTROL_SESSIONCHANGE 0xE
//!   with a WTSSESSION_NOTIFICATION): <https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nc-winsvc-lphandler_function_ex>
//! - WM_WTSSESSION_CHANGE event values: <https://learn.microsoft.com/en-us/windows/win32/termserv/wm-wtssession-change>
//! - SetTokenInformation(TokenSessionId) needs SeTcbPrivilege:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-settokeninformation>
//! - CreateProcessAsUserW: <https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw>
//! - CreateJobObjectW, AssignProcessToJobObject ("a job is associated with the
//!   session of the first process to be assigned to the job"),
//!   JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-createjobobjectw>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-assignprocesstojobobject>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information>
//! - WTSGetActiveConsoleSessionId: <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-wtsgetactiveconsolesessionid>

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, SecurityImpersonation,
    SetTokenInformation, TokenPrimary, TokenSessionId, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_TCB_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_PRIVILEGES,
    TOKEN_QUERY,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::RemoteDesktop::{
    WTSGetActiveConsoleSessionId, WTSSESSION_NOTIFICATION,
};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_RUNNING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_INFORMATION,
    STARTUPINFOW,
};

use crate::cli::Options;
use crate::log;
use crate::run::SERVICE_NAME;
use crate::win::{lock_state, os_version, stamp, wide, OwnedHandle};

const CONTROL_STOP: u32 = 0x1;
const CONTROL_INTERROGATE: u32 = 0x4;
const CONTROL_SHUTDOWN: u32 = 0x5;
const CONTROL_SESSIONCHANGE: u32 = 0xE;
const NO_ERROR: u32 = 0;
const ERROR_CALL_NOT_IMPLEMENTED: u32 = 120;

/// What the handler hands the loop. The stamp is taken in the handler, so it is
/// the moment the SCM delivered the event, not the moment the loop logged it.
enum Event {
    Session {
        at: String,
        kind: u32,
        session: Option<u32>,
    },
    Stop,
}

static OPTS: OnceLock<Options> = OnceLock::new();
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();
static STATUS: AtomicUsize = AtomicUsize::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

pub fn dispatch(opts: Options) -> Result<(), String> {
    opts.require_dir()?;
    OPTS.set(opts)
        .map_err(|_| "the service was started twice".to_owned())?;
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: a NULL-terminated table whose strings outlive the call, which
    // returns only when the service has stopped.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .map_err(|e| format!("not started by the service manager ({e}); use `unlock-probe run`"))
}

fn set_state(state: SERVICE_STATUS_CURRENT_STATE, wait_hint_ms: u32) {
    let handle = STATUS.load(Ordering::Acquire);
    if handle == 0 {
        return;
    }
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    // SAFETY: the handle came from RegisterServiceCtrlHandlerExW.
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(handle as *mut _), &status) };
}

unsafe extern "system" fn handler(
    control: u32,
    event_type: u32,
    event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        CONTROL_STOP | CONTROL_SHUTDOWN => {
            STOPPING.store(true, Ordering::Release);
            set_state(SERVICE_STOP_PENDING, 10_000);
            if let Some(tx) = EVENTS.get() {
                let _ = tx.send(Event::Stop);
            }
            NO_ERROR
        }
        CONTROL_SESSIONCHANGE => {
            let at = stamp();
            let p = event_data.cast::<WTSSESSION_NOTIFICATION>().cast_const();
            let session = if p.is_null() {
                None
            } else {
                // SAFETY: for SERVICE_CONTROL_SESSIONCHANGE the SCM passes a
                // WTSSESSION_NOTIFICATION valid for this call; read_unaligned
                // because nothing documents the buffer's alignment.
                let cb = unsafe { std::ptr::addr_of!((*p).cbSize).read_unaligned() };
                // SAFETY: as above; `cb` says the session id is present.
                (cb >= 8).then(|| unsafe { std::ptr::addr_of!((*p).dwSessionId).read_unaligned() })
            };
            if let Some(tx) = EVENTS.get() {
                let _ = tx.send(Event::Session {
                    at,
                    kind: event_type,
                    session,
                });
            }
            NO_ERROR
        }
        CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let (tx, rx) = mpsc::channel();
    // Set before the handler exists, so no event can find it empty.
    let _ = EVENTS.set(tx);
    let name = wide(SERVICE_NAME);
    // SAFETY: NUL-terminated name; the handler is a 'static function.
    let handle = match unsafe {
        RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None)
    } {
        Ok(h) => h,
        Err(_) => return,
    };
    STATUS.store(handle.0 as usize, Ordering::Release);

    let Some(opts) = OPTS.get() else {
        set_state(SERVICE_STOPPED, 0);
        return;
    };
    let Ok(dir) = opts.require_dir() else {
        set_state(SERVICE_STOPPED, 0);
        return;
    };
    if log::init(&dir.join("service.log")).is_err() {
        set_state(SERVICE_STOPPED, 0);
        return;
    }
    set_state(SERVICE_RUNNING, 0);
    log!("service running; {}", os_version());
    serve(opts, &dir, &rx);
    log!("service stopped");
    set_state(SERVICE_STOPPED, 0);
}

struct Agent {
    process: OwnedHandle,
    /// Held so the job lives as long as the agent should; closing it kills the
    /// agent (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE). `None` if the assignment
    /// was refused.
    _job: Option<OwnedHandle>,
    session: u32,
    pid: u32,
}

impl Agent {
    fn exit_code(&self) -> Option<u32> {
        // SAFETY: our process handle; a zero timeout only polls.
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: valid handle, out param initialised.
        unsafe { GetExitCodeProcess(self.process.0, &mut code) }.ok()?;
        Some(code)
    }

    fn stop(self) {
        // SAFETY: our process handle. The job (dropped right after) would end
        // it too; terminating first also covers a refused assignment.
        let _ = unsafe { TerminateProcess(self.process.0, 0) };
        // SAFETY: as above.
        let _ = unsafe { WaitForSingleObject(self.process.0, 5_000) };
        log!("agent pid {} in session {} stopped", self.pid, self.session);
    }
}

fn serve(opts: &Options, dir: &Path, rx: &Receiver<Event>) {
    let deadline = Instant::now() + Duration::from_secs(u64::from(opts.minutes) * 60);
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            log!("cannot find this program: {e}");
            return;
        }
    };
    let agent_args = format!("agent {}", opts.to_args(dir));
    let mut agent: Option<Agent> = None;
    let mut last_launch: Option<Instant> = None;
    let mut last_console: Option<u32> = None;

    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Event::Stop) => break,
            Ok(Event::Session { at, kind, session }) => {
                // The lock state is read here, moments after the event: the
                // line says so, so the two times are never confused.
                let state = session.map_or_else(|| "-".to_owned(), |s| lock_state(s).to_string());
                log!(
                    "session event {} for session {} delivered at {at}; lock state read now: {state}",
                    event_name(kind),
                    session.map_or_else(|| "?".to_owned(), |s| s.to_string()),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if STOPPING.load(Ordering::Acquire) {
            break;
        }
        if Instant::now() > deadline {
            log!("time limit reached");
            break;
        }

        // SAFETY: no arguments.
        let raw = unsafe { WTSGetActiveConsoleSessionId() };
        let console = (raw != 0xFFFF_FFFF && raw != 0).then_some(raw);
        if console != last_console {
            log!("console session is now {console:?}");
            last_console = console;
        }

        if let Some(a) = &agent {
            let exited = a.exit_code();
            if exited.is_some() || Some(a.session) != console {
                if let Some(code) = exited {
                    log!("agent pid {} exited with {code:#x}", a.pid);
                }
                if let Some(a) = agent.take() {
                    a.stop();
                }
            }
        }
        let backoff_over = last_launch.is_none_or(|t| t.elapsed() > Duration::from_secs(5));
        if agent.is_none() && backoff_over {
            if let Some(session) = console {
                last_launch = Some(Instant::now());
                match launch(session, &exe.display().to_string(), &agent_args) {
                    Ok(a) => agent = Some(a),
                    Err(e) => log!("agent launch into session {session} failed: {e}"),
                }
            }
        }
    }
    if let Some(a) = agent.take() {
        a.stop();
    }
}

fn event_name(kind: u32) -> String {
    match kind {
        0x1 => "CONSOLE_CONNECT".into(),
        0x2 => "CONSOLE_DISCONNECT".into(),
        0x3 => "REMOTE_CONNECT".into(),
        0x4 => "REMOTE_DISCONNECT".into(),
        0x5 => "SESSION_LOGON".into(),
        0x6 => "SESSION_LOGOFF".into(),
        0x7 => "SESSION_LOCK".into(),
        0x8 => "SESSION_UNLOCK".into(),
        0x9 => "SESSION_REMOTE_CONTROL".into(),
        0xA => "SESSION_CREATE".into(),
        0xB => "SESSION_TERMINATE".into(),
        other => format!("event {other:#x}"),
    }
}

fn enable_tcb() -> Result<(), String> {
    let mut own = HANDLE::default();
    // SAFETY: the pseudo-handle of this process; the token is owned below.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut own,
        )
    }
    .map_err(|e| format!("OpenProcessToken: {e}"))?;
    let own = OwnedHandle(own);
    let mut luid = LUID::default();
    // SAFETY: a static NUL-terminated name.
    unsafe { LookupPrivilegeValueW(None, SE_TCB_NAME, &mut luid) }
        .map_err(|e| format!("LookupPrivilegeValueW: {e}"))?;
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: a complete one-entry TOKEN_PRIVILEGES.
    unsafe { AdjustTokenPrivileges(own.0, false, Some(&privileges), 0, None, None) }
        .map_err(|e| format!("AdjustTokenPrivileges: {e}"))?;
    // A privilege the token lacks is reported as success with this error.
    // SAFETY: a thread-local read right after the call.
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err("SeTcbPrivilege is not held".to_owned());
    }
    Ok(())
}

fn launch(session: u32, exe: &str, args: &str) -> Result<Agent, String> {
    enable_tcb()?;
    let mut own = HANDLE::default();
    // SAFETY: the pseudo-handle of this process; owned below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut own) }
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
    let own = OwnedHandle(own);
    let mut dup = HANDLE::default();
    // SAFETY: a token with TOKEN_DUPLICATE; the duplicate is owned below.
    unsafe {
        DuplicateTokenEx(
            own.0,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup,
        )
    }
    .map_err(|e| format!("DuplicateTokenEx: {e}"))?;
    let dup = OwnedHandle(dup);
    // SAFETY: a 4-byte session id for TokenSessionId.
    unsafe {
        SetTokenInformation(
            dup.0,
            TokenSessionId,
            (&session as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .map_err(|e| format!("SetTokenInformation(TokenSessionId): {e}"))?;

    // U3.0 item 7: a fresh job per launch, the agent its first process.
    // SAFETY: an unnamed job with default security; owned below.
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
        .map(OwnedHandle)
        .map_err(|e| format!("CreateJobObjectW: {e}"));
    let job = match job {
        Ok(job) => {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: a complete JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
            match unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            } {
                Ok(()) => Some(job),
                Err(e) => {
                    log!("U3.0 item 7: setting kill-on-close on the job failed: {e}");
                    None
                }
            }
        }
        Err(e) => {
            log!("U3.0 item 7: {e}");
            None
        }
    };

    let mut desktop = wide("winsta0\\default");
    let mut cmdline = wide(&format!("\"{exe}\" {args}"));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: valid token and buffers; the command line is writable, as the
    // function requires; no handles are inherited.
    unsafe {
        CreateProcessAsUserW(
            Some(dup.0),
            None,
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            None,
            None,
            &si,
            &mut pi,
        )
    }
    .map_err(|e| format!("CreateProcessAsUserW: {e}"))?;
    let process = OwnedHandle(pi.hProcess);
    let thread = OwnedHandle(pi.hThread);

    let job = match job {
        Some(job) => {
            // SAFETY: valid job and process handles.
            match unsafe { AssignProcessToJobObject(job.0, process.0) } {
                Ok(()) => {
                    log!("U3.0 item 7: agent pid {} is the first process of a fresh job created in session 0: assignment ok", pi.dwProcessId);
                    Some(job)
                }
                Err(e) => {
                    log!(
                        "U3.0 item 7: assigning agent pid {} to a fresh job was refused: {e}",
                        pi.dwProcessId
                    );
                    None
                }
            }
        }
        None => None,
    };
    // SAFETY: the suspended main thread of the process just created.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        // SAFETY: our process handle.
        let _ = unsafe { TerminateProcess(process.0, 1) };
        return Err("ResumeThread failed".to_owned());
    }
    log!(
        "agent pid {} launched into session {session}",
        pi.dwProcessId
    );
    Ok(Agent {
        process,
        _job: job,
        session,
        pid: pi.dwProcessId,
    })
}
