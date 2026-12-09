//! One log file per role, every line stamped with [`crate::win::stamp`]. The
//! `tracing` output of the shipped `capture` and `codec` crates (for example
//! "hardware H264 encoder failed … trying the software encoder", which is half
//! of the answer to U3.0 item 2) goes to the same file with the same stamp.
//!
//! Each line is written and flushed whole under one lock, so lines from
//! different threads never interleave and a probe that is killed keeps
//! everything logged before.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// Open (append) `path` as this process's log and route `tracing` to it.
pub fn init(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open the log {}: {e}", path.display()))?;
    FILE.set(Mutex::new(file))
        .map_err(|_| "the log was opened twice".to_owned())?;
    // A failure only means another subscriber was set first, which this
    // program never does; the probe's own lines still go to the file.
    let _ = tracing_subscriber::fmt()
        .with_writer(|| TracingWriter)
        .with_ansi(false)
        .without_time()
        .with_target(true)
        .try_init();
    Ok(())
}

/// Write one stamped line, naming the calling thread.
pub fn line(msg: &str) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    write_raw(&format!("{} [{name}] {msg}\n", crate::win::stamp()));
}

fn write_raw(text: &str) {
    match FILE.get() {
        Some(m) => {
            // A poisoned lock only means another thread panicked mid-write;
            // the file itself is still usable.
            let mut f = m.lock().unwrap_or_else(|p| p.into_inner());
            let _ = f.write_all(text.as_bytes());
            let _ = f.flush();
        }
        None => eprint!("{text}"),
    }
}

/// `log!("…", args)`: a stamped line in this role's log.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}

/// Hands each formatted `tracing` event to [`line`]. The fmt layer formats an
/// event into one buffer and writes it in one call, so one call is one event.
struct TracingWriter;

impl Write for TracingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        line(&format!("tracing: {}", text.trim_end()));
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
