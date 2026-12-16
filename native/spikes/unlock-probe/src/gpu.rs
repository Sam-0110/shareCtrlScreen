//! What the GPU side looks like, so a failed hardware encoder or duplication can
//! be told apart from the SYSTEM context: the process's DPI awareness, the DXGI
//! adapters and outputs, and `capture-test`, the same capture and encode as the
//! agent, run as the signed-in user from a normal console.
//!
//! The first device run created the hardware H.264 encoder neither on
//! `Default` nor on `Winlogon` (E_FAIL), and `DuplicateOutput1` was refused
//! with DXGI_ERROR_UNSUPPORTED, probably because the probe, unlike the app
//! (`native/app/sharectrl.manifest`: `PerMonitorV2`), was not DPI aware; the
//! second run shows whether that was the cause.
//!
//! ## References
//! - SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setprocessdpiawarenesscontext>
//! - IDXGIOutput5::DuplicateOutput1 and its remarks on DPI awareness:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_5/nf-dxgi1_5-idxgioutput5-duplicateoutput1>
//! - IDXGIFactory1::EnumAdapters1, DXGI_ADAPTER_DESC1, IDXGIAdapter::EnumOutputs,
//!   DXGI_OUTPUT_DESC: <https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgifactory1-enumadapters1>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_adapter_desc1>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_output_desc>

use std::time::{Duration, Instant};

use capture::Duplicator;
use codec::{Codec, Encoder, EncoderConfig};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Make this process per-monitor DPI aware (v2), as the app's manifest makes
/// the host. Called before any window, device or duplication exists.
pub fn per_monitor_dpi() -> String {
    // SAFETY: a documented constant context; no other state involved.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => "per-monitor DPI aware (v2), as the app".to_owned(),
        Err(e) => format!("could not become per-monitor DPI aware: {e}"),
    }
}

fn utf16(s: &[u16]) -> String {
    let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..len])
}

/// One line per adapter and output: name, PCI vendor and device ids, video
/// memory, software flag, and each output's device name and desktop rectangle.
pub fn adapters() -> String {
    // SAFETY: plain factory creation.
    let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
        Ok(f) => f,
        Err(e) => return format!("CreateDXGIFactory1 failed: {e}"),
    };
    let mut out = String::new();
    for i in 0.. {
        // SAFETY: enumeration ends with an error (DXGI_ERROR_NOT_FOUND).
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        // SAFETY: a live adapter.
        match unsafe { adapter.GetDesc1() } {
            Ok(d) => out.push_str(&format!(
                "adapter {i}: {} (vendor {:#06x}, device {:#06x}, {} MB video memory, flags {:#x})\n",
                utf16(&d.Description),
                d.VendorId,
                d.DeviceId,
                d.DedicatedVideoMemory / (1024 * 1024),
                d.Flags
            )),
            Err(e) => out.push_str(&format!("adapter {i}: GetDesc1 failed: {e}\n")),
        }
        for j in 0.. {
            // SAFETY: as above.
            let Ok(output) = (unsafe { adapter.EnumOutputs(j) }) else {
                break;
            };
            // SAFETY: a live output.
            match unsafe { output.GetDesc() } {
                Ok(o) => {
                    let r = o.DesktopCoordinates;
                    out.push_str(&format!(
                        "  output {j}: {} at ({}, {}) {}x{}, attached to desktop: {}\n",
                        utf16(&o.DeviceName),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        o.AttachedToDesktop.as_bool()
                    ));
                }
                Err(e) => out.push_str(&format!("  output {j}: GetDesc failed: {e}\n")),
            }
        }
    }
    if out.is_empty() {
        out.push_str("no DXGI adapter found\n");
    }
    out.trim_end().to_owned()
}

/// `capture-test`: from the signed-in user's normal console. The same
/// duplication and encoder as the agent, for a few seconds, printed.
pub fn capture_test() -> Result<(), String> {
    // The codec's own lines (why the hardware encoder failed) go to the console.
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .try_init();
    println!("{}", per_monitor_dpi());
    println!("{}", adapters());
    // SAFETY: once, on this thread, before any COM or Media Foundation use.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        println!("CoInitializeEx: {e}");
    }
    let mut dup = Duplicator::new(0, 0).map_err(|e| format!("duplication failed: {e}"))?;
    let dims = dup.dimensions();
    println!("duplication: ok, {dims:?}");
    let mut enc = Encoder::new(
        dup.device(),
        EncoderConfig {
            width: dims.0,
            height: dims.1,
            codec: Codec::H264,
            ..EncoderConfig::default()
        },
    )
    .map_err(|e| format!("encoder failed: {e}"))?;
    println!(
        "encoder: {}",
        if enc.is_hardware() {
            "hardware"
        } else {
            "SOFTWARE"
        }
    );
    println!("move a window for 3 seconds…");
    let (mut frames, mut encoded, mut errors) = (0u32, 0u32, 0u32);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        match dup.acquire(Duration::from_millis(100)) {
            Ok(Some(frame)) => {
                frames += 1;
                if !frame.pointer_only {
                    match enc.encode(&frame.texture) {
                        Ok(_) | Err(codec::Error::NeedMoreInput) => encoded += 1,
                        Err(e) => {
                            errors += 1;
                            if errors == 1 {
                                println!("encode error: {e}");
                            }
                        }
                    }
                }
                dup.release();
            }
            Ok(None) => {}
            Err(e) => {
                errors += 1;
                if errors == 1 {
                    println!("acquire error: {e}");
                }
            }
        }
    }
    println!("{frames} frames, {encoded} encoded, {errors} errors");
    Ok(())
}
