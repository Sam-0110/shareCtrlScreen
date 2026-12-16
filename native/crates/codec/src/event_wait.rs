//! Waiting for an async MFT's next event WITH a deadline.
//!
//! `IMFMediaEventGenerator::GetEvent(0)` blocks until the next event with no
//! timeout. A hardware encoder that wedges (a driver bug, or an output the
//! client never collected — see W9) then freezes the host media thread for
//! good: no frames, and the session cannot even stop, because teardown joins
//! that thread. Polling `GetEvent(MF_EVENT_FLAG_NO_WAIT)` instead would need a
//! sleep between polls, and Windows rounds a sleep up to the ~15.6 ms timer
//! tick — half a frame at 30 fps, on every frame.
//!
//! So: `BeginGetEvent` with a tiny callback that parks the async result in a
//! slot and wakes a condition variable. The waiting thread wakes the moment the
//! event arrives (no added latency on the normal path) and gives up at the
//! deadline. A request still outstanding at the deadline stays outstanding:
//! the next wait picks up its result instead of asking again (a second
//! `BeginGetEvent` while one is pending fails with `MF_E_MULTIPLE_BEGIN`).
//!
//! The callback holds only the slot, never the generator, so a request that
//! never completes creates no reference cycle; shutting the MFT down
//! (`IMFShutdown`, done by the encoder's `Drop`) cancels it.
//!
//! ## References
//! * Media Foundation, "Basic MFT Processing Model" / "Asynchronous MFTs":
//!   events are delivered through `IMFMediaEventGenerator`; `BeginGetEvent`
//!   + `EndGetEvent` is the asynchronous form of `GetEvent`.
//! * `IMFMediaEventGenerator::BeginGetEvent`: one outstanding request at a
//!   time (`MF_E_MULTIPLE_BEGIN`).

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::{implement, Ref};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFMediaEvent, IMFMediaEventGenerator,
};

/// A completed request, handed from Media Foundation's work-queue thread
/// (where `Invoke` runs) to the encoding thread (which calls `EndGetEvent`).
struct Completed(IMFAsyncResult);

// SAFETY: Media Foundation async results are free-threaded: MF invokes the
// callback on one of its work-queue threads and the result is designed to be
// passed to `End...` on whichever thread issued the `Begin...` call. The value
// is only moved between threads (under the slot's mutex), never shared.
unsafe impl Send for Completed {}

/// Where the callback leaves a completed request.
#[derive(Default)]
struct Slot {
    result: Mutex<Option<Completed>>,
    ready: Condvar,
}

#[implement(IMFAsyncCallback)]
struct Callback {
    slot: Arc<Slot>,
}

impl IMFAsyncCallback_Impl for Callback_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        // "Use the defaults" (standard work queue, no flags).
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<'_, IMFAsyncResult>) -> windows::core::Result<()> {
        if let Some(r) = result.as_ref() {
            let mut g = self.slot.result.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(Completed(r.clone()));
            self.slot.ready.notify_all();
        }
        Ok(())
    }
}

/// Waits for one event generator's events, each wait bounded by a deadline.
pub(crate) struct EventWaiter {
    callback: IMFAsyncCallback,
    slot: Arc<Slot>,
    /// A `BeginGetEvent` is outstanding (its result may already be parked).
    pending: bool,
}

impl EventWaiter {
    pub(crate) fn new() -> Self {
        let slot = Arc::new(Slot::default());
        let callback: IMFAsyncCallback = Callback { slot: slot.clone() }.into();
        Self {
            callback,
            slot,
            pending: false,
        }
    }

    /// The generator's next event, or `Ok(None)` if none arrived by
    /// `deadline` (the request then stays outstanding for the next call).
    pub(crate) fn next(
        &mut self,
        events: &IMFMediaEventGenerator,
        deadline: Instant,
    ) -> windows::core::Result<Option<IMFMediaEvent>> {
        if !self.pending {
            // SAFETY: valid generator and callback; no state object.
            unsafe { events.BeginGetEvent(&self.callback, None)? };
            self.pending = true;
        }
        let parked = {
            let mut g = self.slot.result.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(r) = g.take() {
                    break Some(r);
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break None;
                }
                g = self
                    .slot
                    .ready
                    .wait_timeout(g, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        };
        let Some(Completed(result)) = parked else {
            return Ok(None);
        };
        self.pending = false;
        // SAFETY: `result` is the completed request for this generator.
        let event = unsafe { events.EndGetEvent(&result)? };
        Ok(Some(event))
    }
}

/// How long one encode call waits for the hardware encoder in total before it
/// reports the encoder stalled. A healthy encoder answers in milliseconds; this
/// is long enough never to fire on a busy GPU, short enough that a wedged one
/// never freezes the session (stop, teardown and the rebuild in the host loop
/// all stay responsive).
pub(crate) const ENCODE_STALL: Duration = Duration::from_millis(500);
