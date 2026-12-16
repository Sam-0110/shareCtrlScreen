//! `run`: install, start and remove the throwaway service from an
//! administrator's console.
//!
//! The service is marked for deletion right after it starts. The SCM removes a
//! marked service once it has stopped and every handle to it is closed, so the
//! probe leaves nothing behind even if this console is closed: the service then
//! stops itself at its time limit and disappears.
//!
//! ## References
//! - CreateServiceW (`ERROR_SERVICE_EXISTS`, `ERROR_SERVICE_MARKED_FOR_DELETE`):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-createservicew>
//! - DeleteService ("marks a service for deletion … not deleted until all open
//!   handles to the service have been closed and the service is not running"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-deleteservice>
//! - Stopping a service: <https://learn.microsoft.com/en-us/windows/win32/services/stopping-a-service>
//! - Known folders (`FOLDERID_ProgramData` is what `%ProgramData%` names):
//!   <https://learn.microsoft.com/en-us/windows/win32/shell/knownfolderid>

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QueryServiceStatus, StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL,
    SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_WIN32_OWN_PROCESS,
};

use crate::cli::Options;
use crate::win::{stamp, wide};

pub const SERVICE_NAME: &str = "ShareCtrlScreenUnlockProbe";
const DISPLAY_NAME: &str = "ShareCtrlScreen unlock probe (temporary)";
/// `DELETE` standard access right (winnt.h).
const DELETE: u32 = 0x0001_0000;

struct Scm(SC_HANDLE);

impl Drop for Scm {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

pub fn run(opts: &Options) -> Result<(), String> {
    let dir = new_run_dir()?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let bin = format!("\"{}\" service {}", exe.display(), opts.to_args(&dir));

    // SAFETY: plain open of the local SCM; owned by `Scm`.
    let scm = Scm(unsafe {
        OpenSCManagerW(None, None, SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)
    }
    .map_err(|e| {
        format!("cannot open the service manager ({e}); run this from an administrator's console")
    })?);
    let service = create(&scm, &bin)?;

    // SAFETY: a handle with SERVICE_START.
    unsafe { StartServiceW(service.0, None) }
        .map_err(|e| format!("the probe service did not start: {e}"))?;
    // Marked now so that it disappears whatever happens to this console.
    // SAFETY: a handle with DELETE.
    if let Err(e) = unsafe { DeleteService(service.0) } {
        println!("warning: could not mark the probe service for deletion ({e}); remove it later with: sc delete {SERVICE_NAME}");
    }

    println!(
        "{} probe running. Logs and snapshots: {}",
        stamp(),
        dir.display()
    );
    println!(
        "Follow plans/checklists/UNLOCK-U3.0.md now. Press Enter here to stop (it stops by itself after {} minutes).",
        opts.minutes
    );

    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        let _ = tx.send(());
    });
    let deadline = Duration::from_secs(u64::from(opts.minutes) * 60 + 30);
    let started = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stopped(&service) || started.elapsed() > deadline {
                    break;
                }
            }
        }
    }

    stop(&service);
    println!(
        "{} probe stopped. Send the folder {} (see the checklist for what it holds).",
        stamp(),
        dir.display()
    );
    Ok(())
}

fn create(scm: &Scm, bin: &str) -> Result<Scm, String> {
    let name = wide(SERVICE_NAME);
    let display = wide(DISPLAY_NAME);
    let bin_w = wide(bin);
    let access = SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE;
    for attempt in 0..2 {
        // SAFETY: NUL-terminated strings that outlive the call; LocalSystem is
        // the default account (no account name given).
        let r = unsafe {
            CreateServiceW(
                scm.0,
                PCWSTR(name.as_ptr()),
                PCWSTR(display.as_ptr()),
                access,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin_w.as_ptr()),
                None,
                None,
                None,
                None,
                None,
            )
        };
        match r {
            Ok(h) => return Ok(Scm(h)),
            Err(e) if e.code() == ERROR_SERVICE_EXISTS.to_hresult() && attempt == 0 => {
                // Left over from a run that never reached its own cleanup.
                // SAFETY: NUL-terminated name; owned by `Scm`.
                if let Ok(old) = unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), access) } {
                    let old = Scm(old);
                    stop(&old);
                    // SAFETY: a handle with DELETE.
                    let _ = unsafe { DeleteService(old.0) };
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(e) if e.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult() => {
                return Err(format!(
                    "a previous probe service is still being removed. Close any Services window, wait a minute and try again (or restart Windows). ({e})"
                ));
            }
            Err(e) => return Err(format!("cannot create the probe service: {e}")),
        }
    }
    Err("cannot replace the previous probe service; restart Windows and try again".to_owned())
}

fn stopped(service: &Scm) -> bool {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: a handle with SERVICE_QUERY_STATUS; out param initialised.
    unsafe { QueryServiceStatus(service.0, &mut st) }.is_ok()
        && st.dwCurrentState == SERVICE_STOPPED
}

fn stop(service: &Scm) {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: a handle with SERVICE_STOP. "Not running" is fine.
    let _ = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut st) };
    for _ in 0..60 {
        if stopped(service) {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("warning: the probe service did not report stopped within 15 s");
}

/// `%ProgramData%\ShareCtrlScreen\unlock-probe\<UTC time>\`, with a
/// `snapshots` folder inside.
fn new_run_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .ok_or_else(|| "%ProgramData% is not set".to_owned())?;
    new_dir_under(base.join("ShareCtrlScreen"), "")
}

/// A new folder `<base>\unlock-probe\<prefix><date>-<time>` with a
/// `snapshots` folder in it.
pub(crate) fn new_dir_under(base: PathBuf, prefix: &str) -> Result<PathBuf, String> {
    // "2026-12-09 10:11:12.345678Z" → "20261209-101112"
    let s: String = stamp()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    let name = if s.len() == 14 {
        format!("{prefix}{}-{}", &s[..8], &s[8..])
    } else {
        format!("{prefix}run-{}", std::process::id())
    };
    let dir = base.join("unlock-probe").join(name);
    std::fs::create_dir_all(dir.join("snapshots"))
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}
