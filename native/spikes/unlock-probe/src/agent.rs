//! `agent`: SYSTEM, in the signed-in user's session — where plans/10a puts the
//! real agent. Three threads:
//!
//! * **watch** (the main thread): polls the input desktop every 10 ms and the
//!   session's lock state every 50 ms and logs every change (U3.0 items 5, 8);
//!   starts the input test once per lock.
//! * **media**: follows the input desktop, keeps one Desktop Duplication and one
//!   encoder on one D3D11 device across desktop switches (the shape U3.1 gives
//!   the host), creates a second encoder on every switch, and logs what each does
//!   (items 2, 3). Saves snapshots.
//! * **input test** (one per lock, while the session is locked): `SendInput`
//!   from a thread on `Default` and from one on the input desktop, then types the
//!   marker and, unless `--no-enter`, presses Enter (items 1, 4).
//!
//! The pipe of item 6 is served by a fourth thread (`pipe.rs`).
//!
//! ## References
//! - Desktop Duplication: <https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api>
//! - SendInput (returns the number of events inserted; "neither GetLastError nor
//!   the return value will indicate the failure was caused by UIPI blocking"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput>
//! - KEYBDINPUT, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-keybdinput>
//! - MOUSEINPUT, MOUSEEVENTF_ABSOLUTE (0–65535 across the primary monitor):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-mouseinput>
//! - Keyboard scan codes, set 1 (the codes the host injects):
//!   <https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input#scan-codes>
//! - CoInitializeEx: <https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-coinitializeex>
//! - GetUserNameW: <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getusernamew>

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use capture::Duplicator;
use codec::{Codec, Encoder, EncoderConfig};
use windows::core::PWSTR;
use windows::Win32::Foundation::{GetLastError, POINT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::bmp::LastFrame;
use crate::cli::Options;
use crate::log;
use crate::pipe;
use crate::win::{
    input_desktop_name, lock_state, os_version, own_session, LockState, ThreadDesktop,
};

/// Set-1 scan codes for Space, Enter and Backspace.
const SC_SPACE: u16 = 0x39;
const SC_ENTER: u16 = 0x1C;
const SC_BACKSPACE: u16 = 0x0E;

pub fn run(opts: &Options) -> Result<(), String> {
    let dir = opts.require_dir()?;
    log::init(&dir.join("agent.log"))?;
    let session = own_session().ok_or("cannot read this process's session")?;
    log!(
        "agent running as {} in session {session}, pid {}; {}",
        user_name(),
        std::process::id(),
        os_version()
    );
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
    let media = {
        let stop = stop.clone();
        let dir = dir.clone();
        spawn("media", move || media(&dir, &snap_rx, &stop))?
    };

    watch(opts, session, &snap_tx);
    stop.store(true, Ordering::Release);
    let _ = media.join();
    log!("agent done");
    Ok(())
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
    let mut winlogon_since: Option<Instant> = None;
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
        if desktop.as_deref() == Ok("Winlogon") {
            winlogon_since.get_or_insert_with(Instant::now);
        } else {
            winlogon_since = None;
        }

        if tick.is_multiple_of(5) {
            let l = lock_state(session);
            if l != lock {
                log!(
                    "U3.0 item 5: lock state {lock} -> {l}; input desktop now: {}",
                    show(&desktop)
                );
                if l == LockState::Unlocked {
                    tested_this_lock = false;
                }
                lock = l;
            }
        }

        let idle = test.as_ref().is_none_or(JoinHandle::is_finished);
        let settled = winlogon_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(3));
        // Only on the lock screen: a UAC prompt is also on Winlogon, and a
        // Space there would press its focused button.
        if idle
            && settled
            && lock == LockState::Locked
            && !tested_this_lock
            && attempts < opts.attempts
        {
            tested_this_lock = true;
            attempts += 1;
            let attempt = attempts;
            let unicode = attempt.is_multiple_of(2);
            let (marker, enter, snap) = (opts.marker.clone(), opts.enter, snap.clone());
            match spawn("input-test", move || {
                input_test(attempt, unicode, &marker, enter, &snap)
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

fn input_test(attempt: u32, unicode: bool, marker: &str, enter: bool, snap: &Sender<String>) {
    let shot = |label: &str| {
        let _ = snap.send(format!("lock{attempt}-{label}"));
    };
    let pause = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
    log!(
        "input test {attempt} starts (typing with {}); snapshots lock{attempt}-*",
        if unicode {
            "KEYEVENTF_UNICODE"
        } else {
            "scan codes, as the host injects"
        }
    );
    shot("1-start");

    // U3.0 item 4, first half: from a thread attached to Default, which does not
    // have input now.
    let from_default = std::thread::Builder::new()
        .name("input-on-default".to_owned())
        .spawn(|| {
            let mut td = ThreadDesktop::default();
            match td.attach_named("Default") {
                Ok(()) => log!("U3.0 item 4: helper thread attached to Default"),
                Err(e) => log!("U3.0 item 4: attaching a helper thread to Default failed: {e}"),
            }
            log!(
                "U3.0 item 4: Space from the thread on Default: {}",
                send_scancodes(&[SC_SPACE])
            );
        });
    match from_default {
        Ok(h) => {
            let _ = h.join();
        }
        Err(e) => log!("U3.0 item 4: cannot start the helper thread: {e}"),
    }
    pause(1500);
    shot("2-after-space-from-default");

    // Second half: this thread on the input desktop.
    let mut td = ThreadDesktop::default();
    match td.follow_input() {
        Ok((name, _)) => log!("U3.0 item 4: input-test thread attached to {name}"),
        Err(e) => log!("U3.0 item 4: attaching to the input desktop failed: {e}"),
    }
    log!(
        "U3.0 item 4: Space from the thread on the input desktop: {}",
        send_scancodes(&[SC_SPACE])
    );
    pause(1500);
    shot("3-after-space-from-input-desktop");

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

    // If the first Space already lifted the lock-screen picture, the second one
    // went into the box; clear it so the marker is all the box holds (the
    // optional unlock test of the checklist types a real throwaway password).
    log!(
        "U3.0 item 1: Backspace x4 to clear the box: {}",
        send_scancodes(&[SC_BACKSPACE; 4])
    );

    // U3.0 item 1.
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
        log!("U3.0 item 1: Enter: {}", send_scancodes(&[SC_ENTER]));
        pause(2500);
        shot("5-after-enter");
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

fn key(scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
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
fn send(inputs: &[INPUT]) -> String {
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

// ---------------------------------------------------------------- media ----

#[derive(Default)]
struct Stats {
    frames: u64,
    pointer_only: u64,
    timeouts: u64,
    errors: u64,
    early_ok: u64,
    early_bytes: u64,
    early_keyframes: u64,
    early_errors: u64,
}

/// The encoder created on each desktop switch (U3.0 item 2, "can the host
/// create the hardware encoder with the Winlogon desktop up"): it encodes the
/// next frames and reports once.
struct Fresh {
    encoder: Encoder,
    desktop: String,
    left: u32,
    ok: u32,
    bytes: u64,
    first_error: Option<String>,
}

fn config(dims: (u32, u32)) -> EncoderConfig {
    EncoderConfig {
        width: dims.0,
        height: dims.1,
        codec: Codec::H264,
        ..EncoderConfig::default()
    }
}

fn media(dir: &Path, snaps: &Receiver<String>, stop: &AtomicBool) {
    // SAFETY: once, on this thread, before any COM or Media Foundation use.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        log!("CoInitializeEx: {e}");
    }
    let snap_dir: PathBuf = dir.join("snapshots");
    let mut td = ThreadDesktop::default();
    let mut desktop = String::from("<none>");
    let mut switches = 0u32;
    let mut dup: Option<Duplicator> = None;
    let mut last_create_try: Option<Instant> = None;
    let mut last_reinit_try: Option<Instant> = None;
    let mut early: Option<Encoder> = None;
    let mut fresh: Option<Fresh> = None;
    let mut last: Option<LastFrame> = None;
    let mut auto_snap: Option<String> = None;
    let mut snap_seq = 0u32;
    let mut stats = Stats::default();
    let mut stats_at = Instant::now();
    let mut last_error = String::new();
    let mut note = |msg: String| {
        // Repeated errors (a duplication refused every 100 ms) are logged once
        // per change; the stats line counts them.
        if msg != last_error {
            log!("{msg}");
            last_error = msg;
        }
    };

    while !stop.load(Ordering::Acquire) {
        match td.follow_input() {
            Ok((name, true)) => {
                switches += 1;
                log!("U3.0 item 3: media thread attached to {name} (switch {switches})");
                desktop = name;
                auto_snap = Some(format!("switch{switches}-{desktop}"));
                if let Some(d) = dup.as_mut() {
                    match d.reinit() {
                        Ok(()) => log!(
                            "U3.0 item 3: duplication re-created on {desktop} with the same device: ok, {:?}",
                            d.dimensions()
                        ),
                        Err(e) => log!("U3.0 item 3: re-creating the duplication on {desktop} failed: {e}"),
                    }
                    last_reinit_try = Some(Instant::now());
                    // On a still screen the previous one may not have had its
                    // 30 frames; it reports what it got.
                    if let Some(f) = fresh.take() {
                        report_fresh(&f);
                    }
                    fresh = new_fresh(d, &desktop);
                }
            }
            Ok((_, false)) => {}
            // Usually a desktop switch in progress. Capture goes on where the
            // thread is; if the thread can never move (SetThreadDesktop refuses a
            // thread that owns windows or hooks), that is itself a finding.
            Err(e) => note(format!("following the input desktop failed: {e}")),
        }

        if dup.is_none() {
            if last_create_try.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            last_create_try = Some(Instant::now());
            match Duplicator::new(0, 0) {
                Ok(d) => {
                    let dims = d.dimensions();
                    log!("U3.0 item 3: duplication created on {desktop}: {dims:?}");
                    match Encoder::new(d.device(), config(dims)) {
                        Ok(e) => {
                            log!(
                                "U3.0 item 2: the long-lived encoder was created on {desktop}: {}",
                                if e.is_hardware() {
                                    "hardware"
                                } else {
                                    "SOFTWARE (hardware failed, see the tracing line above)"
                                }
                            );
                            early = Some(e);
                        }
                        Err(e) => log!(
                            "U3.0 item 2: creating the long-lived encoder on {desktop} failed: {e}"
                        ),
                    }
                    dup = Some(d);
                    auto_snap.get_or_insert_with(|| format!("start-{desktop}"));
                }
                Err(e) => {
                    note(format!(
                        "U3.0 item 3: creating the duplication on {desktop} failed: {e}"
                    ));
                    continue;
                }
            }
        }
        let Some(d) = dup.as_mut() else { continue };

        match d.acquire(Duration::from_millis(100)) {
            Ok(Some(frame)) => {
                // The acquired surface always holds the whole current desktop
                // image, also when only the pointer moved, so every frame is
                // kept: on a still lock screen pointer-only frames may be all
                // there is, and a snapshot must not show the previous desktop.
                if let Err(e) =
                    LastFrame::update(&mut last, d.device(), d.context(), &frame.texture)
                {
                    note(format!("keeping a copy of the frame failed: {e}"));
                }
                if last.is_some() {
                    if let Some(label) = auto_snap.take() {
                        if let Some(l) = last.as_ref() {
                            snap_seq += 1;
                            save(l, d, &snap_dir, snap_seq, &label);
                        }
                    }
                }
                if frame.pointer_only {
                    stats.pointer_only += 1;
                } else {
                    stats.frames += 1;
                    if let Some(enc) = early.as_mut() {
                        match enc.encode(&frame.texture) {
                            Ok(out) => {
                                stats.early_ok += 1;
                                for f in out {
                                    stats.early_bytes += f.data.len() as u64;
                                    stats.early_keyframes += u64::from(f.keyframe);
                                }
                            }
                            Err(codec::Error::NeedMoreInput) => stats.early_ok += 1,
                            Err(e) => {
                                stats.early_errors += 1;
                                note(format!(
                                    "U3.0 item 2: the long-lived encoder failed on {desktop}: {e}"
                                ));
                            }
                        }
                    }
                    if let Some(f) = fresh.as_mut() {
                        match f.encoder.encode(&frame.texture) {
                            Ok(out) => {
                                f.ok += 1;
                                f.bytes += out.iter().map(|x| x.data.len() as u64).sum::<u64>();
                            }
                            Err(codec::Error::NeedMoreInput) => f.ok += 1,
                            Err(e) => {
                                f.first_error.get_or_insert_with(|| e.to_string());
                            }
                        }
                        f.left = f.left.saturating_sub(1);
                    }
                    if fresh.as_ref().is_some_and(|f| f.left == 0) {
                        if let Some(f) = fresh.take() {
                            report_fresh(&f);
                        }
                    }
                }
                d.release();
            }
            Ok(None) => stats.timeouts += 1,
            Err(capture::Error::AccessLost | capture::Error::AccessDenied) => {
                stats.errors += 1;
                note(format!(
                    "U3.0 item 3: duplication on {desktop} lost or denied; re-creating"
                ));
                if last_reinit_try.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) {
                    last_reinit_try = Some(Instant::now());
                    if let Err(e) = d.reinit() {
                        note(format!(
                            "U3.0 item 3: re-creating the duplication on {desktop} failed: {e}"
                        ));
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Err(e) => {
                stats.errors += 1;
                note(format!(
                    "U3.0 item 3: acquiring a frame on {desktop} failed: {e}"
                ));
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        while let Ok(label) = snaps.try_recv() {
            snap_seq += 1;
            match (last.as_ref(), dup.as_ref()) {
                (Some(l), Some(d)) => save(l, d, &snap_dir, snap_seq, &label),
                _ => log!("snapshot {label}: no frame captured yet"),
            }
        }

        if stats_at.elapsed() >= Duration::from_secs(5) {
            log!(
                "stats on {desktop} (5 s): frames {} (+{} pointer-only), timeouts {}, errors {}; long-lived encoder: {} ok, {} bytes, {} keyframes, {} errors",
                stats.frames,
                stats.pointer_only,
                stats.timeouts,
                stats.errors,
                stats.early_ok,
                stats.early_bytes,
                stats.early_keyframes,
                stats.early_errors
            );
            stats = Stats::default();
            stats_at = Instant::now();
        }
    }
    if let Some(f) = fresh.take() {
        report_fresh(&f);
    }
}

fn new_fresh(d: &Duplicator, desktop: &str) -> Option<Fresh> {
    match Encoder::new(d.device(), config(d.dimensions())) {
        Ok(encoder) => {
            log!(
                "U3.0 item 2: a new encoder created on {desktop}: {}",
                if encoder.is_hardware() {
                    "hardware"
                } else {
                    "SOFTWARE (hardware failed, see the tracing line above)"
                }
            );
            Some(Fresh {
                encoder,
                desktop: desktop.to_owned(),
                left: 30,
                ok: 0,
                bytes: 0,
                first_error: None,
            })
        }
        Err(e) => {
            log!("U3.0 item 2: creating a new encoder on {desktop} failed: {e}");
            None
        }
    }
}

fn report_fresh(f: &Fresh) {
    log!(
        "U3.0 item 2: the encoder created on {} encoded {} of {} frames ({} bytes){}",
        f.desktop,
        f.ok,
        30 - f.left,
        f.bytes,
        f.first_error
            .as_ref()
            .map_or_else(String::new, |e| format!("; first error: {e}"))
    );
}

fn save(l: &LastFrame, d: &Duplicator, dir: &Path, seq: u32, label: &str) {
    let safe: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("{seq:03}-{safe}.bmp"));
    match l.save(d.device(), d.context(), &path) {
        Ok((w, h)) => log!("snapshot {} ({w}x{h})", path.display()),
        Err(e) => log!("snapshot {label} failed: {e}"),
    }
}
