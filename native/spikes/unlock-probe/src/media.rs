//! The agent's media thread (U3.0 items 2 and 3): Desktop Duplication and the
//! encoder, followed across desktop switches, with snapshots.
//!
//! The first device run showed that after the first desktop switch every frame
//! request failed for the rest of the run, also back on `Default` after
//! unlocking, although re-creating the duplication on the same device reported
//! success. So when frames stop, recovery climbs a ladder and logs which rung
//! brings them back. That is the answer U3.1 needs, because U3.1 plans to keep one
//! device (and its encoder) across switches:
//!
//! * **A, same device**: `Duplicator::reinit` (what the host does today), up to
//!   [`SAME_DEVICE_TRIES`] times;
//! * **B, new device**: the whole `Duplicator` is dropped first, so this process
//!   holds no duplication of the output, then a new one is created with a new
//!   device (and new encoders on it), up to [`NEW_DEVICE_TRIES`] times;
//! * **C, new thread**: the thread returns and `agent.rs` starts a new media
//!   thread, as Microsoft's Desktop Duplication sample does after an expected
//!   error.
//!
//! Every error is logged by kind (`AccessLost`, `AccessDenied`, other HRESULT),
//! not merged. Snapshots name the time of the frame they show and are marked
//! `STALE` when no frame has arrived since the last desktop switch.
//!
//! ## References
//! - Desktop Duplication API: <https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api>
//! - IDXGIOutput1::DuplicateOutput (E_INVALIDARG, E_ACCESSDENIED,
//!   DXGI_ERROR_UNSUPPORTED): <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput>
//! - IDXGIOutputDuplication::AcquireNextFrame (DXGI_ERROR_ACCESS_LOST,
//!   E_ACCESSDENIED): <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutputduplication-acquirenextframe>
//! - Microsoft's Desktop Duplication sample, which restarts its duplication
//!   threads (new device, new thread) after an expected error:
//!   <https://github.com/microsoftarchive/msdn-code-gallery-microsoft/tree/master/Official%20Windows%20Platform%20Sample/DXGI%20desktop%20duplication%20sample>
//! - CoInitializeEx: <https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-coinitializeex>

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use capture::Duplicator;
use codec::{Codec, Encoder, EncoderConfig};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::bmp::LastFrame;
use crate::log;
use crate::win::{stamp, ThreadDesktop};

/// Rung A: re-creations of the duplication on the same device before rung B.
const SAME_DEVICE_TRIES: u32 = 3;
/// Rung B: new devices on this thread before rung C (a new thread).
const NEW_DEVICE_TRIES: u32 = 3;
/// At most one recovery step per this interval.
const STEP_INTERVAL: Duration = Duration::from_millis(250);
/// How many frames the encoder created on each switch encodes before it reports.
const FRESH_FRAMES: u32 = 30;

/// What survives from one media thread to the next (rung C).
pub struct Carry {
    pub snaps: Receiver<String>,
    pub switches: u32,
    pub snap_seq: u32,
    pub thread_no: u32,
}

/// Why the loop ended.
enum Why {
    Stop,
    NewThread,
}

/// Why a media thread returned.
pub enum Exit {
    Stopped,
    /// Rung C: frames did not come back with a new device on this thread.
    NewThread(Carry),
}

#[derive(Default)]
struct Stats {
    frames: u64,
    pointer_only: u64,
    timeouts: u64,
    lost: u64,
    denied: u64,
    other: u64,
    early_ok: u64,
    early_bytes: u64,
    early_keyframes: u64,
    early_errors: u64,
}

/// The encoder created on each desktop switch: "can the host create the encoder
/// with this desktop up". It encodes the next frames and reports once.
struct Fresh {
    encoder: Encoder,
    desktop: String,
    left: u32,
    ok: u32,
    bytes: u64,
    first_error: Option<String>,
}

/// Where recovery stands since the last good frame.
#[derive(Default)]
struct Ladder {
    same_device: u32,
    new_device: u32,
    since: Option<Instant>,
    last_step: Option<Instant>,
}

fn config(dims: (u32, u32)) -> EncoderConfig {
    EncoderConfig {
        width: dims.0,
        height: dims.1,
        codec: Codec::H264,
        ..EncoderConfig::default()
    }
}

fn kind(hw: bool) -> &'static str {
    if hw {
        "hardware"
    } else {
        "SOFTWARE (hardware failed, see the tracing lines above)"
    }
}

pub fn run(dir: &Path, mut carry: Carry, stop: &AtomicBool) -> Exit {
    // SAFETY: once, on this thread, before any COM or Media Foundation use.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        log!("CoInitializeEx: {e}");
    }
    let t = carry.thread_no;
    log!("media thread {t} starts");
    let snap_dir = dir.join("snapshots");
    let mut td = ThreadDesktop::default();
    let mut desktop = String::from("<none>");
    let mut switch_at = Instant::now();
    let mut dup: Option<Duplicator> = None;
    let mut device_no = 0u32;
    let mut last_create_try: Option<Instant> = None;
    let mut early: Option<Encoder> = None;
    let mut fresh: Option<Fresh> = None;
    let mut last: Option<LastFrame> = None;
    // When and on which switch the kept frame was captured.
    let mut last_at = String::new();
    let mut last_switch = 0u32;
    let mut auto_snap: Option<String> = None;
    let mut ladder = Ladder::default();
    let mut first_frame_logged = false;
    let mut stats = Stats::default();
    let mut stats_at = Instant::now();
    let mut last_note = String::new();
    let mut note = |msg: String| {
        // The same failure every 100 ms is logged once; the stats count them.
        if msg != last_note {
            log!("{msg}");
            last_note = msg;
        }
    };

    let why = loop {
        if stop.load(Ordering::Acquire) {
            break Why::Stop;
        }
        match td.follow_input() {
            Ok((name, true)) => {
                carry.switches += 1;
                let n = carry.switches;
                log!("U3.0 item 3: media thread {t} attached to {name} (switch {n})");
                desktop = name;
                switch_at = Instant::now();
                first_frame_logged = false;
                auto_snap = Some(format!("switch{n}-{desktop}"));
                if let Some(f) = fresh.take() {
                    report_fresh(&f);
                }
                if let Some(d) = dup.as_mut() {
                    // Rung A at once: what the host does on a switch today.
                    ladder.same_device += 1;
                    ladder.last_step = Some(Instant::now());
                    ladder.since.get_or_insert_with(Instant::now);
                    match d.reinit() {
                        Ok(()) => log!("U3.0 item 3: duplication re-created on {desktop}, same device {device_no}: ok"),
                        Err(e) => log!("U3.0 item 3: re-creating the duplication on {desktop}, same device {device_no}, failed: {e}"),
                    }
                    fresh = new_fresh(d, &desktop);
                }
            }
            Ok((_, false)) => {}
            // Usually a switch in progress. Capture goes on where the thread is;
            // a thread that can never move is itself a finding.
            Err(e) => note(format!("following the input desktop failed: {e}")),
        }

        if dup.is_none() {
            if last_create_try.is_some_and(|t| t.elapsed() < STEP_INTERVAL) {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            last_create_try = Some(Instant::now());
            match Duplicator::new(0, 0) {
                Ok(d) => {
                    device_no += 1;
                    let dims = d.dimensions();
                    log!("U3.0 item 3: duplication created on {desktop} with new device {device_no} (thread {t}): {dims:?}");
                    match Encoder::new(d.device(), config(dims)) {
                        Ok(e) => {
                            log!(
                                "U3.0 item 2: long-lived encoder created on {desktop}, device {device_no}: {}",
                                kind(e.is_hardware())
                            );
                            early = Some(e);
                        }
                        Err(e) => {
                            early = None;
                            log!("U3.0 item 2: creating the long-lived encoder on {desktop} failed: {e}");
                        }
                    }
                    dup = Some(d);
                    auto_snap.get_or_insert_with(|| format!("device{device_no}-{desktop}"));
                }
                Err(e) => {
                    note(format!(
                        "U3.0 item 3: creating a duplication with a new device on {desktop} failed: {e}"
                    ));
                    if ladder.since.is_some() {
                        ladder.new_device += 1;
                        if ladder.new_device > NEW_DEVICE_TRIES {
                            break Why::NewThread;
                        }
                    }
                    continue;
                }
            }
        }
        let Some(d) = dup.as_mut() else { continue };

        match d.acquire(Duration::from_millis(100)) {
            Ok(Some(frame)) => {
                if let Some(since) = ladder.since.take() {
                    log!(
                        "U3.0 item 3: frames are back on {desktop} after {} ms: {} same-device re-creations, {} new devices, thread {t}, device {device_no}",
                        since.elapsed().as_millis(),
                        ladder.same_device,
                        ladder.new_device
                    );
                }
                ladder = Ladder::default();
                if !first_frame_logged {
                    first_frame_logged = true;
                    log!(
                        "U3.0 item 3: first frame on {desktop} {} ms after switch {} ({})",
                        switch_at.elapsed().as_millis(),
                        carry.switches,
                        if frame.pointer_only {
                            "pointer-only"
                        } else {
                            "new pixels"
                        }
                    );
                }
                // The acquired surface always holds the whole current desktop
                // image, also when only the pointer moved, so every frame is kept.
                match LastFrame::update(&mut last, d.device(), d.context(), &frame.texture) {
                    Ok(()) => {
                        last_at = stamp();
                        last_switch = carry.switches;
                    }
                    Err(e) => note(format!("keeping a copy of the frame failed: {e}")),
                }
                if let (Some(label), Some(l)) = (auto_snap.take(), last.as_ref()) {
                    carry.snap_seq += 1;
                    save(l, d, &snap_dir, carry.snap_seq, &label, &last_at, false);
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
                                    "U3.0 item 2: the long-lived encoder (device {device_no}) failed on {desktop}: {e}"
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
            Err(e) => {
                let what = match &e {
                    capture::Error::AccessLost => {
                        stats.lost += 1;
                        "DXGI_ERROR_ACCESS_LOST".to_owned()
                    }
                    capture::Error::AccessDenied => {
                        stats.denied += 1;
                        "E_ACCESSDENIED".to_owned()
                    }
                    other => {
                        stats.other += 1;
                        other.to_string()
                    }
                };
                note(format!(
                    "U3.0 item 3: AcquireNextFrame on {desktop} (thread {t}, device {device_no}): {what}"
                ));
                ladder.since.get_or_insert_with(Instant::now);
                if ladder
                    .last_step
                    .is_some_and(|s| s.elapsed() < STEP_INTERVAL)
                {
                    std::thread::sleep(Duration::from_millis(50));
                } else {
                    ladder.last_step = Some(Instant::now());
                    if ladder.same_device < SAME_DEVICE_TRIES {
                        ladder.same_device += 1;
                        match d.reinit() {
                            Ok(()) => note(format!("U3.0 item 3: rung A: duplication re-created on {desktop}, same device {device_no}: ok")),
                            Err(e) => note(format!("U3.0 item 3: rung A: re-creating on {desktop}, same device {device_no}, failed: {e}")),
                        }
                    } else if ladder.new_device < NEW_DEVICE_TRIES {
                        ladder.new_device += 1;
                        log!("U3.0 item 3: rung B: dropping device {device_no} and its encoders, then a new device on {desktop}");
                        // Everything bound to the old device goes with it, the
                        // duplication first: this process then duplicates
                        // nothing when the new device asks.
                        if let Some(f) = fresh.take() {
                            report_fresh(&f);
                        }
                        early = None;
                        last = None;
                        dup = None;
                        last_create_try = None;
                    } else {
                        log!("U3.0 item 3: rung C: frames did not come back with {NEW_DEVICE_TRIES} new devices on thread {t}; a new thread takes over");
                        break Why::NewThread;
                    }
                }
            }
        }

        while let Ok(label) = carry.snaps.try_recv() {
            carry.snap_seq += 1;
            match (last.as_ref(), dup.as_ref()) {
                (Some(l), Some(d)) => {
                    let stale = last_switch < carry.switches;
                    save(l, d, &snap_dir, carry.snap_seq, &label, &last_at, stale);
                }
                _ => log!("snapshot {label}: no frame kept on the current device"),
            }
        }

        if stats_at.elapsed() >= Duration::from_secs(5) {
            log!(
                "stats on {desktop} (5 s, thread {t}, device {device_no}): frames {} (+{} pointer-only), timeouts {}, lost {}, denied {}, other errors {}; long-lived encoder: {} ok, {} bytes, {} keyframes, {} errors",
                stats.frames,
                stats.pointer_only,
                stats.timeouts,
                stats.lost,
                stats.denied,
                stats.other,
                stats.early_ok,
                stats.early_bytes,
                stats.early_keyframes,
                stats.early_errors
            );
            stats = Stats::default();
            stats_at = Instant::now();
        }
    };
    if let Some(f) = fresh.take() {
        report_fresh(&f);
    }
    log!("media thread {t} ends");
    match why {
        Why::Stop => Exit::Stopped,
        Why::NewThread => Exit::NewThread(carry),
    }
}

fn new_fresh(d: &Duplicator, desktop: &str) -> Option<Fresh> {
    match Encoder::new(d.device(), config(d.dimensions())) {
        Ok(encoder) => {
            log!(
                "U3.0 item 2: a new encoder created on {desktop}: {}",
                kind(encoder.is_hardware())
            );
            Some(Fresh {
                encoder,
                desktop: desktop.to_owned(),
                left: FRESH_FRAMES,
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
        FRESH_FRAMES - f.left,
        f.bytes,
        f.first_error
            .as_ref()
            .map_or_else(String::new, |e| format!("; first error: {e}"))
    );
}

fn save(
    l: &LastFrame,
    d: &Duplicator,
    dir: &Path,
    seq: u32,
    label: &str,
    frame_at: &str,
    stale: bool,
) {
    let mut safe: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stale {
        safe.push_str("-STALE");
    }
    let path = dir.join(format!("{seq:03}-{safe}.bmp"));
    match l.save(d.device(), d.context(), &path) {
        Ok((w, h)) => log!(
            "snapshot {} ({w}x{h}), showing the frame captured at {frame_at}{}",
            path.display(),
            if stale {
                "; STALE: no frame has arrived since the last desktop switch"
            } else {
                ""
            }
        ),
        Err(e) => log!("snapshot {label} failed: {e}"),
    }
}
