//! `agent`: SYSTEM, in the signed-in user's session — where plans/10a puts the
//! real agent. Its threads:
//!
//! * **watch** (the main thread): polls the input desktop every 10 ms and the
//!   session's lock state every 50 ms and logs every change (U3.0 items 5, 8);
//!   starts the input test once per lock.
//! * **media** (`media.rs`): capture and encode across desktop switches (items 2,
//!   3); replaced by a new thread when frames do not come back otherwise.
//! * **input test** (one per lock, only while the session is locked): items 1, 4.
//! * **pipe** (`pipe.rs`): item 6.
//!
//! What the first device run changed here: while locked, the input desktop was
//! `Winlogon` only briefly; the lock-screen picture was on `Default`, and
//! `Winlogon` came back only when the password or PIN screen appeared. So the
//! input test starts once the session has been locked for a few seconds,
//! whichever desktop has input, and logs whether an injected Space brings up
//! the password screen. And it typed into the user's desktop after a quick
//! unlock: now it checks before every step that the session is still locked.
//!
//! ## References
//! - SendInput (returns the number of events inserted; "neither GetLastError nor
//!   the return value will indicate the failure was caused by UIPI blocking"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput>
//! - KEYBDINPUT, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-keybdinput>
//! - MOUSEINPUT, MOUSEEVENTF_ABSOLUTE (0–65535 across the primary monitor):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-mouseinput>
//! - Keyboard scan codes, set 1 (the codes the host injects):
//!   <https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input#scan-codes>
//! - GetUserNameW: <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getusernamew>

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{GetLastError, POINT};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::cli::Options;
use crate::log;
use crate::media::{self, Carry, Exit};
use crate::win::{
    input_desktop_name, lock_state, os_version, own_session, LockState, ThreadDesktop,
};
use crate::{gpu, pipe};

/// Set-1 scan codes for Space, Enter and Backspace.
pub(crate) const SC_SPACE: u16 = 0x39;
const SC_ENTER: u16 = 0x1C;
const SC_BACKSPACE: u16 = 0x0E;

/// How long the session must have been locked before the input test starts.
const LOCKED_FOR: Duration = Duration::from_secs(5);
/// How long the input test waits for the password screen after a Space.
const WINLOGON_WAIT: Duration = Duration::from_secs(5);

pub fn run(opts: &Options) -> Result<(), String> {
    let dir = opts.require_dir()?;
    log::init(&dir.join("agent.log"))?;
    // Before any device or duplication exists, as the app's manifest does it.
    let dpi = gpu::per_monitor_dpi();
    let session = own_session().ok_or("cannot read this process's session")?;
    log!(
        "agent running as {} in session {session}, pid {}; {}; {dpi}",
        user_name(),
        std::process::id(),
        os_version()
    );
    log!("graphics:\n{}", gpu::adapters());
    match input_desktop_name() {
        Ok(n) => log!(
            "input desktop at start: {n}; lock state at start: {}",
            lock_state(session)
        ),
        Err(e) => log!(
            "input desktop at start: unreadable ({e}); lock state at start: {}",
            lock_state(session)
        ),
    }

    // U3.0 item 6. The first instance exists before the self-test opens it.
    match pipe::create_instance() {
        Ok(first) => {
            let greeting = format!(
                "hello from the probe agent, pid {}, session {session}\n",
                std::process::id()
            );
            spawn("pipe", move || pipe::serve(first, greeting))?;
            match pipe::inspect() {
                Ok(report) => {
                    log!("U3.0 item 6, the agent opening its own pipe as a client:\n{report}")
                }
                Err(e) => log!("U3.0 item 6: {e}"),
            }
        }
        Err(e) => log!("U3.0 item 6: {e}"),
    }

    let stop = Arc::new(AtomicBool::new(false));
    let (snap_tx, snap_rx) = mpsc::channel::<String>();
    let supervisor = {
        let stop = stop.clone();
        spawn("media-supervisor", move || {
            supervise_media(&dir, snap_rx, &stop)
        })?
    };

    watch(opts, session, &snap_tx);
    stop.store(true, Ordering::Release);
    let _ = supervisor.join();
    log!("agent done");
    Ok(())
}

/// Runs media threads one after another: rung C of `media.rs` ends a thread,
/// and a new one starts with what the old one carried.
fn supervise_media(dir: &std::path::Path, snaps: mpsc::Receiver<String>, stop: &Arc<AtomicBool>) {
    let mut carry = Carry {
        snaps,
        switches: 0,
        snap_seq: 0,
        thread_no: 1,
    };
    loop {
        let (d, s) = (dir.to_owned(), stop.clone());
        let name = format!("media-{}", carry.thread_no);
        let handle = match std::thread::Builder::new()
            .name(name)
            .spawn(move || media::run(&d, carry, &s))
        {
            Ok(h) => h,
            Err(e) => {
                log!("cannot start a media thread: {e}");
                return;
            }
        };
        match handle.join() {
            Ok(Exit::Stopped) => return,
            Ok(Exit::NewThread(mut c)) => {
                c.thread_no += 1;
                carry = c;
                if stop.load(Ordering::Acquire) {
                    return;
                }
                // A new thread every few seconds at most, whatever happens.
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(_) => {
                log!("a media thread panicked; capture ends");
                return;
            }
        }
    }
}

fn spawn<F: FnOnce() + Send + 'static>(name: &str, f: F) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .map_err(|e| format!("cannot start the {name} thread: {e}"))
}

fn user_name() -> String {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer's length in characters is passed and updated.
    match unsafe { GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len) } {
        Ok(()) => String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]),
        Err(e) => format!("<unknown user: {e}>"),
    }
}

// ---------------------------------------------------------------- watch ----

fn watch(opts: &Options, session: u32, snap: &Sender<String>) {
    let deadline = Instant::now() + Duration::from_secs(u64::from(opts.minutes) * 60 + 60);
    let mut desktop: Result<String, String> = Err("<not read yet>".to_owned());
    let mut lock = lock_state(session);
    let mut locked_since: Option<Instant> = (lock == LockState::Locked).then(Instant::now);
    let mut tested_this_lock = false;
    let mut attempts = 0u32;
    let mut test: Option<JoinHandle<()>> = None;
    let mut tick = 0u64;

    while Instant::now() < deadline {
        let now = input_desktop_name().map_err(|e| e.to_string());
        if now != desktop {
            log!(
                "U3.0 items 5/8: input desktop {} -> {}; lock state read now: {}",
                show(&desktop),
                show(&now),
                lock_state(session)
            );
            desktop = now;
        }

        if tick.is_multiple_of(5) {
            let l = lock_state(session);
            if l != lock {
                log!(
                    "U3.0 item 5: lock state {lock} -> {l}; input desktop now: {}",
                    show(&desktop)
                );
                if l == LockState::Locked {
                    locked_since = Some(Instant::now());
                } else {
                    locked_since = None;
                    tested_this_lock = false;
                }
                lock = l;
            }
        }

        let idle = test.as_ref().is_none_or(JoinHandle::is_finished);
        let settled = locked_since.is_some_and(|t| t.elapsed() >= LOCKED_FOR);
        // Only while locked: a UAC prompt in an unlocked session is also on
        // Winlogon, and a Space there would press its focused button.
        if idle && settled && !tested_this_lock && attempts < opts.attempts {
            tested_this_lock = true;
            attempts += 1;
            let attempt = attempts;
            let unicode = attempt.is_multiple_of(2);
            let (marker, enter, snap) = (opts.marker.clone(), opts.enter, snap.clone());
            match spawn("input-test", move || {
                input_test(attempt, session, unicode, &marker, enter, &snap)
            }) {
                Ok(h) => test = Some(h),
                Err(e) => log!("{e}"),
            }
        }

        tick += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(h) = test {
        let _ = h.join();
    }
}

fn show(r: &Result<String, String>) -> String {
    match r {
        Ok(n) => n.clone(),
        Err(e) => format!("<unreadable: {e}>"),
    }
}

// ----------------------------------------------------------- input test ----

fn input_test(
    attempt: u32,
    session: u32,
    unicode: bool,
    marker: &str,
    enter: bool,
    snap: &Sender<String>,
) {
    let shot = |label: &str| {
        let _ = snap.send(format!("lock{attempt}-{label}"));
    };
    let pause = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
    // INVARIANT: nothing is sent unless the session is locked right before.
    // The first run typed the marker and Enter into the user's desktop after
    // the user unlocked during the test. A window of a few microseconds between
    // this check and the send remains; the steps are seconds apart.
    let still_locked = |step: &str| {
        let l = lock_state(session);
        if l == LockState::Locked {
            true
        } else {
            log!("input test {attempt} stopped before {step}: the session is {l}; nothing more is sent");
            false
        }
    };
    let input = input_desktop_name().unwrap_or_else(|e| format!("<unreadable: {e}>"));
    log!(
        "input test {attempt} starts on input desktop {input} (typing with {}); snapshots lock{attempt}-*",
        if unicode {
            "KEYEVENTF_UNICODE"
        } else {
            "scan codes, as the host injects"
        }
    );
    shot("1-start");

    // U3.0 item 4, first half: from a thread on the desktop without input.
    let other = if input == "Winlogon" {
        "Default"
    } else {
        "Winlogon"
    };
    if !still_locked("the Space from the other desktop") {
        return;
    }
    let helper = std::thread::Builder::new()
        .name("input-on-other".to_owned())
        .spawn(move || {
            let mut td = ThreadDesktop::default();
            match td.attach_named(other) {
                Ok(()) => log!("U3.0 item 4: helper thread attached to {other}"),
                Err(e) => log!("U3.0 item 4: attaching a helper thread to {other} failed: {e}"),
            }
            log!(
                "U3.0 item 4: Space from the thread on {other} (no input): {}",
                send_scancodes(&[SC_SPACE])
            );
        });
    match helper {
        Ok(h) => {
            let _ = h.join();
        }
        Err(e) => log!("U3.0 item 4: cannot start the helper thread: {e}"),
    }
    pause(1500);
    shot("2-after-space-from-other-desktop");

    // U3.0 items 1 and 4: Space from a thread on the input desktop. On the
    // lock-screen picture (Default) this should bring up the password screen
    // (Winlogon); the watch thread logs the switch with its time.
    let mut td = ThreadDesktop::default();
    match td.follow_input() {
        Ok((name, _)) => log!("U3.0 item 4: input-test thread attached to {name}"),
        Err(e) => log!("U3.0 item 4: attaching to the input desktop failed: {e}"),
    }
    if !still_locked("the Space from the input desktop") {
        return;
    }
    let sent = Instant::now();
    log!(
        "U3.0 items 1/4: Space from the thread on the input desktop: {}",
        send_scancodes(&[SC_SPACE])
    );
    let mut now_on = String::new();
    while sent.elapsed() < WINLOGON_WAIT {
        now_on = input_desktop_name().unwrap_or_default();
        if now_on == "Winlogon" {
            break;
        }
        pause(50);
    }
    log!(
        "U3.0 item 1: {} ms after the Space the input desktop is {now_on}",
        sent.elapsed().as_millis()
    );
    pause(1000);
    shot("3-after-space-from-input-desktop");
    if now_on != "Winlogon" {
        log!("U3.0 item 1: the password screen did not come up; nothing is typed");
        return;
    }

    match td.follow_input() {
        Ok((name, _)) => log!("U3.0 item 1: input-test thread attached to {name}"),
        Err(e) => log!("U3.0 item 1: attaching to the password screen failed: {e}"),
    }
    if !still_locked("the mouse move") {
        return;
    }
    log!(
        "U3.0 item 4: mouse move to the centre of the primary monitor: {}",
        send_mouse_centre()
    );
    let mut p = POINT::default();
    // SAFETY: out param initialised; reads the cursor of this thread's desktop.
    match unsafe { GetCursorPos(&mut p) } {
        Ok(()) => log!("U3.0 item 4: GetCursorPos now ({}, {})", p.x, p.y),
        Err(e) => log!("U3.0 item 4: GetCursorPos failed: {e}"),
    }

    // A Space may have gone into the box; clear it so the marker is all the
    // box holds (the optional unlock test types a throwaway password).
    if !still_locked("the Backspaces") {
        return;
    }
    log!(
        "U3.0 item 1: Backspace x4 to clear the box: {}",
        send_scancodes(&[SC_BACKSPACE; 4])
    );
    if !still_locked("typing the marker") {
        return;
    }
    let typed = if unicode {
        send_unicode(marker)
    } else {
        let codes: Vec<u16> = marker.bytes().filter_map(scancode).collect();
        send_scancodes(&codes)
    };
    log!(
        "U3.0 item 1: typed the {}-character marker: {typed}",
        marker.len()
    );
    pause(1000);
    shot("4-after-typing-marker");
    if enter {
        if !still_locked("Enter") {
            return;
        }
        log!("U3.0 item 1: Enter: {}", send_scancodes(&[SC_ENTER]));
        pause(2500);
        shot("5-after-enter");
        log!(
            "U3.0 item 1: after Enter the session is {}",
            lock_state(session)
        );
    }
    log!("input test {attempt} done; compare the lock{attempt}-* snapshots");
}

/// Set-1 make codes for `0-9` and `a-z` (US positions; the password box gets
/// whatever character the session's layout maps them to, which is why the
/// default marker is digits).
fn scancode(b: u8) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    match b {
        b'1'..=b'9' => Some(u16::from(b - b'1') + 0x02),
        b'0' => Some(0x0B),
        b'a'..=b'z' => Some(LETTERS[usize::from(b - b'a')]),
        _ => None,
    }
}

pub(crate) fn key(scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Press and release each code, one key at a time as the viewer sends them.
fn send_scancodes(codes: &[u16]) -> String {
    let mut inputs = Vec::new();
    for &c in codes {
        inputs.push(key(c, KEYEVENTF_SCANCODE));
        inputs.push(key(c, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP));
    }
    send(&inputs)
}

fn send_unicode(text: &str) -> String {
    let mut inputs = Vec::new();
    for u in text.encode_utf16() {
        inputs.push(key(u, KEYEVENTF_UNICODE));
        inputs.push(key(u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    send(&inputs)
}

fn send_mouse_centre() -> String {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 32768,
                dy: 32768,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send(&[input])
}

/// One SendInput call per event, so a partial refusal shows where it started.
pub(crate) fn send(inputs: &[INPUT]) -> String {
    let mut inserted = 0;
    let mut first_error = None;
    for i in inputs {
        // SAFETY: one complete INPUT; the size is that of the structure.
        let n = unsafe { SendInput(std::slice::from_ref(i), std::mem::size_of::<INPUT>() as i32) };
        if n == 1 {
            inserted += 1;
        } else if first_error.is_none() {
            // SAFETY: a thread-local read right after the call.
            first_error = Some(unsafe { GetLastError() });
        }
    }
    match first_error {
        None => format!("SendInput inserted {inserted} of {} events", inputs.len()),
        Some(e) => format!(
            "SendInput inserted {inserted} of {} events; first refusal: {}",
            inputs.len(),
            windows::core::Error::from(e.to_hresult())
        ),
    }
}
