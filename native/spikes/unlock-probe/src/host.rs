//! `host-test`: U3.0 items 9 and 10 on one PC, with no viewer and no service.
//!
//! Run from the signed-in user's normal console, it does what the shipped host
//! does with its main stream, with the shipped crates:
//!
//! * capture: `elevation::InputDesktopFollower::follow` and
//!   `capture::Duplicator` on adapter 0, output 0, created once; after an error,
//!   `follow` then `Duplicator::reinit` on the same device, retried every 250 ms
//!   while it fails or while the duplication it re-created is lost again at
//!   once (`DdaCapture::reinit` and the host loop,
//!   `crates/platform-windows/src/adapters.rs`, `crates/engine/src/media/host.rs`;
//!   since U3.1b `reinit` releases the lost duplication first, so a build of this
//!   commit or later measures the fixed host);
//! * encode: one `codec::Encoder` on the duplication's device, built once, as the
//!   host builds it once per capture object.
//!
//! What it adds is the measuring:
//!
//! * **Item 10** (does the host get frames back after a lock on its existing
//!   device?): every outage is logged with how long it lasted, how many
//!   `reinit`s it took, and whether the frames came back on the **same** device.
//!   If the input desktop has been reachable for 2 s and the duplication on the
//!   old device still fails, the old `Duplicator` is dropped (so this process
//!   holds no duplication of the output) and a new one, with a new device and a
//!   new encoder, is tried: 10a §4.1's fallback. The log says which one brought
//!   the frames back. Between the two (added after the first `host-test` run,
//!   where only the new device worked) it tries U3.1b's candidate fix: the old
//!   duplication is released and the output duplicated again **on the same
//!   device**, which is what Microsoft's documentation asks for after
//!   `DXGI_ERROR_ACCESS_LOST`. Every distinct error the frame requests return in
//!   an outage is logged with its count, so the kind of failure is known.
//! * **Item 9** (does the host capture and inject on the lock-screen curtain?):
//!   the frames captured while the session is locked and `Default` has input
//!   are counted and the first of each lock is saved as a snapshot. Once per
//!   lock, after 5 s on the curtain, this process (as the user, like the host)
//!   moves the mouse, then presses Space, and logs whether the password screen
//!   (`Winlogon`) comes up.
//!
//! What it cannot show: the shipped host launched by the service has UIAccess,
//! which lets its input reach windows of a higher integrity; this process has
//! not. So input that reaches the curtain here reaches it from the service's
//! host too; input refused here may still work from that host. The log says
//! so with the result.
//!
//! ## References
//! - OpenInputDesktop, SetThreadDesktop (through `elevation::InputDesktopFollower`):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop>
//! - IDXGIOutputDuplication::AcquireNextFrame (DXGI_ERROR_ACCESS_LOST: "the
//!   application must release the IDXGIOutputDuplication interface and create a
//!   new IDXGIOutputDuplication"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutputduplication-acquirenextframe>
//! - IDXGIOutput1::DuplicateOutput ("A process can have only one desktop
//!   duplication interface on a single desktop output"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput>
//! - SendInput and UIPI ("neither GetLastError nor the return value will
//!   indicate the failure was caused by UIPI blocking"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput>
//! - IDXGIOutput5::DuplicateOutput1 (U3.1b's re-duplication, as `capture` does it):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_5/nf-dxgi1_5-idxgioutput5-duplicateoutput1>
//! - WTSQuerySessionInformationW, WTSSessionInfoEx (the lock state):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw>

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use capture::Duplicator;
use codec::{Codec, Encoder, EncoderConfig};
use elevation::InputDesktopFollower;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};

use crate::agent::{key, send, SC_SPACE};
use crate::bmp::LastFrame;
use crate::log;
use crate::win::{input_desktop_name, lock_state, os_version, own_session, LockState};

/// How long the curtain must have had input before the input test starts.
const CURTAIN_FOR: Duration = Duration::from_secs(5);
/// How long each step of the input test waits for the password screen.
const STEP_WAIT: Duration = Duration::from_secs(3);
/// How long the desktop must have been reachable, with the duplication on the
/// old device still failing, before a new device is tried.
const FALLBACK_AFTER: Duration = Duration::from_secs(2);
/// The host loop's wait between failed `reinit`s.
const RETRY: Duration = Duration::from_millis(250);
/// The test ends this long after the first unlock that follows a lock.
const AFTER_UNLOCK: Duration = Duration::from_secs(20);

/// What the two threads found, for the summary.
#[derive(Default)]
struct Findings {
    locks: u32,
    unlocks: u32,
    /// Frames captured while the session was locked and `Default` had input.
    curtain_frames: u64,
    curtain_snapshots: Vec<String>,
    input_tests: Vec<String>,
    /// One line per outage that ended: how and after how long.
    recoveries: Vec<String>,
    fallbacks: u32,
    /// What U3.1b's candidate (release, then duplicate on the same device) did.
    release_first: Vec<String>,
    frames: u64,
    encoded: u64,
    encode_errors: u64,
    first_encode_error: Option<String>,
}

/// What the watcher sees, for the capture thread.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// The session is locked (both readings agree only where the watcher says).
    locked: AtomicBool,
    /// `Default` has input.
    on_default: AtomicBool,
    /// A snapshot of the curtain is wanted (set at each lock).
    want_curtain_snapshot: AtomicBool,
    /// The capture works; the user may lock the PC.
    ready: AtomicBool,
    findings: Mutex<Findings>,
}

impl Shared {
    fn findings(&self) -> MutexGuard<'_, Findings> {
        // A poisoned lock only means a thread panicked while counting.
        self.findings.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub fn run(seconds: u32) -> Result<(), String> {
    let dir = crate::run::new_dir_under(local_app_data()?.join("ShareCtrlScreen"), "host")?;
    crate::log::init(&dir.join("host-test.log"))?;
    println!("host-test: logging to {}", dir.display());
    println!("Getting ready (a few seconds); do not lock the PC yet…");
    log!("unlock-probe host-test, {}", os_version());
    log!("{}", crate::gpu::per_monitor_dpi());
    log!("{}", crate::gpu::adapters());
    let session = own_session().ok_or("cannot read this process's session")?;
    let at_start = lock_state(session);
    log!("session {session}, lock state at start: {at_start}");

    let shared = Arc::new(Shared::default());
    if at_start == LockState::Locked {
        // The lock happened before the test was ready: the lock itself is not
        // measured, but the curtain still is.
        log!("the PC was already locked when the test started");
        shared.want_curtain_snapshot.store(true, Ordering::SeqCst);
    }
    let watcher = {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("watch".to_owned())
            .spawn(move || watch(session, seconds, &shared))
            .map_err(|e| format!("cannot start the watcher thread: {e}"))?
    };
    capture_loop(&dir, &shared, seconds);
    shared.stop.store(true, Ordering::SeqCst);
    if watcher.join().is_err() {
        log!("the watcher thread panicked");
    }
    let summary = summary(&shared.findings());
    log!("SUMMARY\n{summary}");
    println!("\n{summary}\n\nEverything is in {}", dir.display());
    Ok(())
}

fn local_app_data() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "%LOCALAPPDATA% is not set".to_owned())
}

// ------------------------------------------------------------- watcher ----

/// Polls the input desktop every 10 ms and the lock state every 50 ms, logs
/// every change, runs the input test once per lock, and ends the test.
fn watch(session: u32, seconds: u32, shared: &Shared) {
    let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
    let mut desktop = String::new();
    let mut lock = lock_state(session);
    let mut ever_locked = lock == LockState::Locked;
    let mut curtain_since: Option<Instant> = None;
    let mut tested_this_lock = false;
    let mut back_at: Option<Instant> = None;
    let mut tick = 0u64;
    shared.locked.store(ever_locked, Ordering::SeqCst);

    while Instant::now() < deadline && !shared.stop.load(Ordering::SeqCst) {
        let now = input_desktop_name().unwrap_or_else(|e| format!("<unreadable: {e}>"));
        if now != desktop {
            log!(
                "input desktop {desktop:?} -> {now:?}; lock state now: {}",
                lock_state(session)
            );
            desktop = now;
            shared
                .on_default
                .store(desktop == "Default", Ordering::SeqCst);
        }
        if tick.is_multiple_of(5) {
            let l = lock_state(session);
            if l != lock {
                log!("lock state {lock} -> {l}; input desktop now: {desktop:?}");
                let locked = l == LockState::Locked;
                shared.locked.store(locked, Ordering::SeqCst);
                if locked {
                    ever_locked = true;
                    tested_this_lock = false;
                    shared.want_curtain_snapshot.store(true, Ordering::SeqCst);
                    shared.findings().locks += 1;
                } else if l == LockState::Unlocked && ever_locked {
                    shared.findings().unlocks += 1;
                    back_at.get_or_insert_with(Instant::now);
                }
                lock = l;
            }
        }
        let on_curtain = lock == LockState::Locked && desktop == "Default";
        curtain_since = match (on_curtain, curtain_since) {
            (true, None) => Some(Instant::now()),
            (true, s) => s,
            (false, _) => None,
        };
        if !tested_this_lock && curtain_since.is_some_and(|t| t.elapsed() >= CURTAIN_FOR) {
            tested_this_lock = true;
            let result = input_test(session);
            log!("ITEM 9 (input): {result}");
            shared.findings().input_tests.push(result);
            // The test polled the desktop itself; read it afresh next pass.
            desktop.clear();
            curtain_since = None;
        }
        if back_at.is_some_and(|t| t.elapsed() >= AFTER_UNLOCK) {
            log!("20 s after the unlock: the test ends");
            break;
        }
        tick += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    shared.stop.store(true, Ordering::SeqCst);
}

/// On the curtain, as the user: a mouse move, then Space if the move did not
/// bring up the password screen. Checks before each step that the session is
/// still locked and `Default` still has input, so it never presses anything on
/// the user's own desktop or on a password screen someone already opened.
fn input_test(session: u32) -> String {
    let still_on_curtain = || {
        lock_state(session) == LockState::Locked
            && input_desktop_name().is_ok_and(|n| n == "Default")
    };
    if !still_on_curtain() {
        return "skipped: the curtain was gone before the test started".to_owned();
    }
    let moved = send(&[mouse_nudge(8), mouse_nudge(-8)]);
    log!("ITEM 9: mouse moved on the curtain: {moved}");
    if let Some(ms) = wait_for_winlogon() {
        return format!(
            "a mouse move ({moved}) brought up the password screen after {ms} ms: input from \
             a user process reaches the curtain"
        );
    }
    if !still_on_curtain() {
        return format!(
            "mouse move: {moved}; the curtain was then gone without the password screen \
             appearing (someone touched the PC?)"
        );
    }
    let space = send(&[
        key(SC_SPACE, KEYEVENTF_SCANCODE),
        key(SC_SPACE, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP),
    ]);
    log!("ITEM 9: Space pressed on the curtain: {space}");
    match wait_for_winlogon() {
        Some(ms) => format!(
            "the mouse move ({moved}) did not lift the curtain; Space ({space}) brought up the \
             password screen after {ms} ms: input from a user process reaches the curtain"
        ),
        None => format!(
            "neither a mouse move ({moved}) nor Space ({space}) brought up the password screen \
             within {} s each. As the user without UIAccess input does not reach the curtain; \
             the service's host has UIAccess and may still reach it (not shown by this test)",
            STEP_WAIT.as_secs()
        ),
    }
}

/// Polls every 10 ms for `Winlogon` to have input; returns after how long.
fn wait_for_winlogon() -> Option<u128> {
    let start = Instant::now();
    while start.elapsed() < STEP_WAIT {
        // A refused open is also what this process gets while Winlogon has
        // input: it may not open that desktop at all.
        match input_desktop_name() {
            Ok(n) if n == "Winlogon" => return Some(start.elapsed().as_millis()),
            Err(_) => return Some(start.elapsed().as_millis()),
            Ok(_) => {}
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn mouse_nudge(dx: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

// ------------------------------------------------------------- capture ----

/// An outage of the capture: from the first failed acquire to the next frame.
struct Outage {
    since: Instant,
    reinits: u32,
    /// The input desktop could be followed continuously since then.
    reachable_since: Option<Instant>,
    /// The duplication failed while the desktop was reachable.
    failed_while_reachable: bool,
    /// The last (follow, reinit) outcome logged, to log changes only.
    last: String,
    /// The old device was given up in this outage.
    new_device: bool,
    /// Each distinct error the frame requests returned, with its count.
    errors: BTreeMap<String, u32>,
    /// The last `reinit` succeeded and no frame request has worked since: the
    /// next `reinit` waits 250 ms first, as the host loop does (U3.1b).
    reinit_unproven: bool,
}

impl Outage {
    fn errors(&self) -> String {
        if self.errors.is_empty() {
            return "none".to_owned();
        }
        self.errors
            .iter()
            .map(|(e, n)| format!("{n}x {e}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// An error's text on one line (HRESULT messages carry line breaks).
fn one_line(e: &dyn std::fmt::Display) -> String {
    e.to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn capture_loop(dir: &Path, shared: &Shared, seconds: u32) {
    // SAFETY: once, on this thread, before any COM or Media Foundation use.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        log!("CoInitializeEx: {e}");
    }
    let mut follower = InputDesktopFollower::new();
    let mut dup: Option<(Duplicator, Option<Encoder>)> = None;
    let mut outage: Option<Outage> = None;
    let mut last_frame: Option<LastFrame> = None;
    let mut snap_no = 0u32;
    let mut open_error = String::new();

    while !shared.stop.load(Ordering::SeqCst) {
        let Some((d, enc)) = dup.as_mut() else {
            // At start, and after the old device was given up: a new
            // Duplicator, which creates its own device.
            match follower.follow() {
                Ok(moved) if moved => log!("capture thread attached to {:?}", follower.current()),
                Ok(_) => {}
                Err(e) => log!("follow: {e}"),
            }
            match Duplicator::new(0, 0) {
                Ok(d) => {
                    log!("duplication created on a new device, {:?}", d.dimensions());
                    let enc = new_encoder(&d);
                    dup = Some((d, enc));
                    open_error.clear();
                    if !shared.ready.swap(true, Ordering::SeqCst) {
                        println!(
                            "READY. Lock the PC now (Windows key + L). Then touch nothing: about \
                             5 seconds after the lock screen appears, this test moves the mouse \
                             and presses Space by itself. When the password screen is up, sign \
                             in, then KEEP MOVING THE MOUSE for 10 seconds. The test ends 20 \
                             seconds after you are back, or after {seconds} seconds."
                        );
                    }
                }
                Err(e) => {
                    let e = e.to_string();
                    if e != open_error {
                        log!("creating the duplication failed: {e}; retrying every 250 ms");
                        open_error = e;
                    }
                    std::thread::sleep(RETRY);
                }
            }
            continue;
        };
        match d.acquire(Duration::from_millis(100)) {
            Ok(Some(frame)) => {
                if let Some(o) = outage.take() {
                    let line = format!(
                        "capture came back after {} ms and {} reinit(s), on {}{}; frame request \
                         errors meanwhile: {}",
                        o.since.elapsed().as_millis(),
                        o.reinits,
                        if o.new_device {
                            "a NEW device (the old one was given up)"
                        } else {
                            "the SAME device"
                        },
                        if o.failed_while_reachable && !o.new_device {
                            " (after failing while the desktop was reachable)"
                        } else {
                            ""
                        },
                        o.errors()
                    );
                    log!("ITEM 10: {line}");
                    shared.findings().recoveries.push(line);
                }
                let mut f = shared.findings();
                f.frames += 1;
                let curtain = shared.locked.load(Ordering::SeqCst)
                    && shared.on_default.load(Ordering::SeqCst);
                if curtain {
                    f.curtain_frames += 1;
                }
                drop(f);
                if curtain && shared.want_curtain_snapshot.swap(false, Ordering::SeqCst) {
                    snap_no += 1;
                    let path = dir
                        .join("snapshots")
                        .join(format!("{snap_no:02}-curtain.bmp"));
                    let saved =
                        LastFrame::update(&mut last_frame, d.device(), d.context(), &frame.texture)
                            .and_then(|()| {
                                last_frame
                                    .as_ref()
                                    .ok_or_else(|| "no frame kept".to_owned())
                                    .and_then(|l| l.save(d.device(), d.context(), &path))
                            });
                    match saved {
                        Ok((w, h)) => {
                            log!(
                                "ITEM 9 (capture): a frame of the curtain, saved as {} ({w}x{h})",
                                path.display()
                            );
                            shared
                                .findings()
                                .curtain_snapshots
                                .push(path.display().to_string());
                        }
                        Err(e) => {
                            log!("ITEM 9 (capture): a frame of the curtain; saving it failed: {e}")
                        }
                    }
                }
                if !frame.pointer_only {
                    if let Some(enc) = enc.as_mut() {
                        let r = enc.encode(&frame.texture);
                        let mut f = shared.findings();
                        match r {
                            Ok(_) | Err(codec::Error::NeedMoreInput) => f.encoded += 1,
                            Err(e) => {
                                f.encode_errors += 1;
                                if f.first_encode_error.is_none() {
                                    log!("encode error: {e}");
                                    f.first_encode_error = Some(e.to_string());
                                }
                            }
                        }
                    }
                }
                d.release();
            }
            // A still screen: the duplication works, nothing new to show.
            Ok(None) => {}
            Err(e) => {
                let o = outage.get_or_insert_with(|| {
                    log!(
                        "ITEM 10: capture lost ({}); locked: {}, Default has input: {}",
                        one_line(&e),
                        shared.locked.load(Ordering::SeqCst),
                        shared.on_default.load(Ordering::SeqCst)
                    );
                    Outage {
                        since: Instant::now(),
                        reinits: 0,
                        reachable_since: None,
                        failed_while_reachable: false,
                        last: String::new(),
                        new_device: false,
                        errors: BTreeMap::new(),
                        reinit_unproven: false,
                    }
                });
                let text = one_line(&e);
                let n = o.errors.entry(text.clone()).or_default();
                *n += 1;
                if *n == 1 {
                    log!(
                        "ITEM 10: frame request error after {} ms: {text}",
                        o.since.elapsed().as_millis()
                    );
                }
                // What the host does: follow the input desktop, then reinit.
                let follow = follower.follow();
                if follow.is_ok() {
                    if o.reachable_since.is_none() {
                        o.reachable_since = Some(Instant::now());
                    }
                    o.failed_while_reachable = true;
                } else {
                    o.reachable_since = None;
                }
                if std::mem::take(&mut o.reinit_unproven) {
                    std::thread::sleep(RETRY);
                }
                o.reinits += 1;
                let reinit = d.reinit();
                o.reinit_unproven = reinit.is_ok();
                let now = format!(
                    "follow: {}; reinit on the same device: {}",
                    match &follow {
                        Ok(_) => format!("ok ({:?})", follower.current()),
                        Err(e) => format!("refused ({e})"),
                    },
                    match &reinit {
                        Ok(()) => "ok".to_owned(),
                        Err(e) => e.to_string(),
                    }
                );
                if now != o.last {
                    log!("ITEM 10: after {} ms: {now}", o.since.elapsed().as_millis());
                    o.last = now;
                }
                let stuck = o
                    .reachable_since
                    .is_some_and(|t| t.elapsed() >= FALLBACK_AFTER);
                if stuck && !o.new_device {
                    log!(
                        "ITEM 10: the input desktop has been reachable for {} s and the host's \
                         reinit on the old device still gives no frame (errors: {})",
                        FALLBACK_AFTER.as_secs(),
                        o.errors()
                    );
                    o.new_device = true;
                    if let Some((d, enc)) = dup.take() {
                        // U3.1b's candidate: release the duplication, keep the
                        // device (this clone and the encoder hold it), duplicate
                        // again on it.
                        let device = d.device().clone();
                        drop(d);
                        let r = same_device_after_release(&device);
                        log!("ITEM 10 (U3.1b): release, then duplicate on the SAME device: {r}");
                        shared.findings().release_first.push(r);
                        // Encoder first: it holds a reference to the old device.
                        drop(enc);
                        drop(device);
                    }
                    log!("ITEM 10: giving the old device up and trying a new one (10a §4.1's fallback)");
                    shared.findings().fallbacks += 1;
                    continue;
                }
                if reinit.is_err() {
                    std::thread::sleep(RETRY);
                }
            }
        }
    }
    if let Some(o) = outage {
        let line = format!(
            "the capture was still lost when the test ended ({} ms, {} reinit(s), last: {}; \
             errors: {})",
            o.since.elapsed().as_millis(),
            o.reinits,
            o.last,
            o.errors()
        );
        log!("ITEM 10: {line}");
        shared.findings().recoveries.push(line);
    }
}

/// How long U3.1b's candidate is given to deliver a frame.
const RELEASE_FIRST_WAIT: Duration = Duration::from_secs(3);

/// Duplicate output 0 of adapter 0 again on `device`, whose old duplication
/// was released, and wait for a frame. As `capture::duplicate_output` does it:
/// `DuplicateOutput1` with BGRA, else `DuplicateOutput`.
fn same_device_after_release(device: &ID3D11Device) -> String {
    let dupl = match duplicate_on(device) {
        Ok(d) => d,
        Err(e) => return format!("duplicating again failed: {e}"),
    };
    let start = Instant::now();
    let mut timeouts = 0u32;
    let mut errors: BTreeMap<String, u32> = BTreeMap::new();
    while start.elapsed() < RELEASE_FIRST_WAIT {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: a live duplication; out params initialised.
        match unsafe { dupl.AcquireNextFrame(100, &mut info, &mut resource) } {
            Ok(()) => {
                // SAFETY: matched with the successful AcquireNextFrame above.
                let _ = unsafe { dupl.ReleaseFrame() };
                return format!(
                    "WORKS: a frame {} ms after duplicating again ({timeouts} timeouts, errors \
                     before it: {errors:?})",
                    start.elapsed().as_millis()
                );
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => timeouts += 1,
            Err(e) => {
                *errors.entry(one_line(&e)).or_default() += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    format!(
        "no frame within {} s ({timeouts} timeouts of 100 ms, errors: {errors:?}){}",
        RELEASE_FIRST_WAIT.as_secs(),
        if errors.is_empty() {
            "; only timeouts can also mean a still screen (was the mouse moving?)"
        } else {
            ""
        }
    )
}

fn duplicate_on(device: &ID3D11Device) -> Result<IDXGIOutputDuplication, String> {
    // SAFETY: standard DXGI enumeration and duplication on a live device.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {}", one_line(&e)))?;
        let adapter = factory
            .EnumAdapters1(0)
            .map_err(|e| format!("EnumAdapters1(0): {}", one_line(&e)))?;
        let output = adapter
            .EnumOutputs(0)
            .map_err(|e| format!("EnumOutputs(0): {}", one_line(&e)))?;
        let mut first = String::new();
        if let Ok(output5) = output.cast::<IDXGIOutput5>() {
            let formats: [DXGI_FORMAT; 1] = [DXGI_FORMAT_B8G8R8A8_UNORM];
            match output5.DuplicateOutput1(device, 0, &formats) {
                Ok(d) => return Ok(d),
                Err(e) => first = format!("DuplicateOutput1: {}; ", one_line(&e)),
            }
        }
        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| format!("{first}IDXGIOutput1: {}", one_line(&e)))?;
        output1
            .DuplicateOutput(device)
            .map_err(|e| format!("{first}DuplicateOutput: {}", one_line(&e)))
    }
}

fn new_encoder(d: &Duplicator) -> Option<Encoder> {
    let (width, height) = d.dimensions();
    match Encoder::new(
        d.device(),
        EncoderConfig {
            width,
            height,
            codec: Codec::H264,
            ..EncoderConfig::default()
        },
    ) {
        Ok(e) => {
            log!(
                "encoder on this device: {}",
                if e.is_hardware() {
                    "hardware"
                } else {
                    "SOFTWARE"
                }
            );
            Some(e)
        }
        Err(e) => {
            log!("creating the encoder failed: {e}");
            None
        }
    }
}

// ------------------------------------------------------------- summary ----

fn summary(f: &Findings) -> String {
    let mut s = String::from("host-test summary (U3.0 items 9 and 10)\n");
    s.push_str(&format!(
        "locks seen: {}, unlocks seen: {}\nframes: {} ({} encoded, {} encode errors{})\n",
        f.locks,
        f.unlocks,
        f.frames,
        f.encoded,
        f.encode_errors,
        f.first_encode_error
            .as_ref()
            .map_or_else(String::new, |e| format!("; first: {e}"))
    ));
    s.push_str(&format!(
        "item 9, capture: {} frame(s) captured on the curtain; snapshots: {}\n",
        f.curtain_frames,
        if f.curtain_snapshots.is_empty() {
            "none".to_owned()
        } else {
            f.curtain_snapshots.join(", ")
        }
    ));
    if f.input_tests.is_empty() {
        s.push_str("item 9, input: not run (the curtain never had input for 5 s)\n");
    }
    for t in &f.input_tests {
        s.push_str(&format!("item 9, input: {t}\n"));
    }
    if f.recoveries.is_empty() {
        s.push_str("item 10: the capture was never lost\n");
    }
    for r in &f.recoveries {
        s.push_str(&format!("item 10: {r}\n"));
    }
    for r in &f.release_first {
        s.push_str(&format!(
            "item 10, U3.1b (release, then duplicate on the same device): {r}\n"
        ));
    }
    s.push_str(&format!(
        "item 10: the old device was given up {} time(s)",
        f.fallbacks
    ));
    s
}
