//! Command line. The `run` command forwards its options to the service, and the
//! service forwards them to the agent, on their command lines, so every role
//! parses the same flags here.

use std::path::PathBuf;

pub const USAGE: &str = "\
usage:
  unlock-probe run [--minutes N] [--marker DIGITS_OR_LETTERS] [--attempts N] [--no-enter]
      From an administrator's console. Starts the probe until Enter is pressed or N minutes
      pass (default 30). Logs and snapshots go to a new folder under
      %ProgramData%\\ShareCtrlScreen\\unlock-probe\\.
      --marker    what the input test types into the lock screen (default 13579;
                  lower-case letters and digits, 1 to 16 of them). Never a real password.
      --attempts  how many locks get the input test (default 2, at most 5). Each test
                  with Enter is one wrong sign-in attempt.
      --no-enter  type the marker but never press Enter (no failed sign-in attempt).
  unlock-probe pipe-client
      From the signed-in user's normal console while the probe runs: opens the agent's
      pipe the way the host would and prints what Windows says about its server.
  unlock-probe capture-test
      From the signed-in user's normal console: the agent's capture and encoder, run as
      you for 3 seconds, to compare with what the agent gets as SYSTEM.
  unlock-probe host-test [--seconds N]
      From the signed-in user's normal console, no administrator and no service: what the
      shipped host's capture and encoder do across a lock, and whether input from a user
      process lifts the lock-screen curtain (U3.0 items 9 and 10). Lock the PC after
      starting it; it presses Space on the lock screen by itself. Ends 20 seconds after
      you sign back in, or after N seconds (default 180). Logs and snapshots go to a new
      folder under %LOCALAPPDATA%\\ShareCtrlScreen\\unlock-probe\\.
  unlock-probe service ... / unlock-probe agent ...
      Started by the probe itself; not for use by hand.";

/// Options shared by `run`, `service` and `agent`.
#[derive(Debug, Clone)]
pub struct Options {
    /// The run's folder. Chosen by `run`; required by `service` and `agent`.
    pub dir: Option<PathBuf>,
    pub minutes: u32,
    pub marker: String,
    pub attempts: u32,
    pub enter: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dir: None,
            minutes: 30,
            marker: "13579".to_owned(),
            attempts: 2,
            enter: true,
        }
    }
}

impl Options {
    /// The flags that reproduce these options on another role's command line.
    /// Every value is checked by [`parse`] to hold no quote or space except the
    /// folder, which is quoted.
    pub fn to_args(&self, dir: &std::path::Path) -> String {
        let mut s = format!(
            "--dir \"{}\" --minutes {} --marker {} --attempts {}",
            dir.display(),
            self.minutes,
            self.marker,
            self.attempts
        );
        if !self.enter {
            s.push_str(" --no-enter");
        }
        s
    }

    pub fn require_dir(&self) -> Result<PathBuf, String> {
        self.dir
            .clone()
            .ok_or_else(|| "--dir is required for this role".to_owned())
    }
}

#[derive(Debug)]
pub enum Command {
    Help,
    Run(Options),
    Service(Options),
    Agent(Options),
    PipeClient,
    CaptureTest,
    HostTest { seconds: u32 },
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    match first.as_str() {
        "help" | "--help" | "-h" | "/?" => Ok(Command::Help),
        "run" => parse_options(rest).map(Command::Run),
        "service" => parse_options(rest).map(Command::Service),
        "agent" => parse_options(rest).map(Command::Agent),
        "pipe-client" if rest.is_empty() => Ok(Command::PipeClient),
        "pipe-client" => Err("pipe-client takes no options".to_owned()),
        "capture-test" if rest.is_empty() => Ok(Command::CaptureTest),
        "capture-test" => Err("capture-test takes no options".to_owned()),
        "host-test" => match rest {
            [] => Ok(Command::HostTest { seconds: 180 }),
            [flag, n] if flag == "--seconds" => Ok(Command::HostTest {
                seconds: number(n, "--seconds", 60, 900)?,
            }),
            _ => Err("host-test takes only --seconds N".to_owned()),
        },
        other => Err(format!("unknown command '{other}'")),
    }
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut opts = Options::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "--dir" => opts.dir = Some(PathBuf::from(value("--dir")?)),
            "--minutes" => {
                opts.minutes = number(&value("--minutes")?, "--minutes", 1, 240)?;
            }
            "--attempts" => {
                opts.attempts = number(&value("--attempts")?, "--attempts", 0, 5)?;
            }
            "--marker" => {
                let m = value("--marker")?;
                let ok = (1..=16).contains(&m.len())
                    && m.bytes()
                        .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
                if !ok {
                    return Err("--marker takes 1 to 16 lower-case letters or digits".to_owned());
                }
                opts.marker = m;
            }
            "--no-enter" => opts.enter = false,
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok(opts)
}

fn number(s: &str, name: &str, min: u32, max: u32) -> Result<u32, String> {
    match s.parse::<u32>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(format!("{name} takes a number from {min} to {max}")),
    }
}
