//! `unlock-probe`: the U3.0 device spike of plans/10-REMOTE-UNLOCK.md §4.
//!
//! One executable, six roles:
//!
//! * `run` (an administrator's console): installs a throwaway LocalSystem service
//!   pointing at this executable, starts it, marks it for deletion at once (so it
//!   disappears when it stops, even if this console is closed), and waits for
//!   Enter or the time limit. Every finding goes to a new folder under
//!   `%ProgramData%\ShareCtrlScreen\unlock-probe\`.
//! * `service` (started by the SCM): logs every session-change event with a
//!   precise timestamp and launches `agent` into the console session the way
//!   plans/10a §3.7 will launch the real agent (own token, session id set,
//!   suspended, a fresh job object).
//! * `agent` (SYSTEM, in the user's session): follows the input desktop and logs
//!   what Desktop Duplication, the hardware encoder, `SendInput` and the pipe do
//!   there. While the session is locked it runs the input test once per lock.
//! * `pipe-client` (the signed-in user's normal console): opens the agent's pipe
//!   as the host would and reports what the server checks of 10a §3.4 return.
//! * `capture-test` (the same console): the agent's capture and encoder, run as
//!   the user, to tell a machine's limits from the SYSTEM context's.
//! * `host-test` (the same console, no service): the shipped host's capture and
//!   encoder across a lock, and input on the lock-screen curtain, as the user
//!   (U3.0 items 9 and 10, on one PC with no viewer).
//!
//! What each question of U3.0 reads from the logs is in
//! plans/checklists/UNLOCK-U3.0.md.

#[cfg(windows)]
mod agent;
#[cfg(windows)]
mod bmp;
#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod log;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod run;
#[cfg(windows)]
mod svc;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("unlock-probe: {e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let result = match command {
        cli::Command::Help => {
            println!("{}", cli::USAGE);
            Ok(())
        }
        cli::Command::Run(opts) => run::run(&opts),
        cli::Command::Service(opts) => svc::dispatch(opts),
        cli::Command::Agent(opts) => agent::run(&opts),
        cli::Command::PipeClient => pipe::client(),
        cli::Command::CaptureTest => gpu::capture_test(),
        cli::Command::HostTest { seconds } => host::run(seconds),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("unlock-probe: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "unlock-probe answers questions about Windows' lock screen; it runs on Windows only."
    );
    std::process::exit(2);
}
