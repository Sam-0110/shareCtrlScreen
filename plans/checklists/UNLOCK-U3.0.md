# UNLOCK-U3.0: the device spike before the agent is built (tester checklist)

What this answers: the eight questions of `plans/10-REMOTE-UNLOCK.md` §4 U3.0. Microsoft's
documentation leaves each of them open (plan 10 §8), and nothing of U3 beyond this spike is built
until they are answered. **A "no" to question 1 sends U3's design back to review** (plan 10 §9
item 11).

The tool is `native/spikes/unlock-probe`. It does not touch ShareCtrlScreen's install, its
service or its config. It installs a **temporary** LocalSystem service (`ShareCtrlScreenUnlockProbe`).
That service launches a SYSTEM process (the "agent") into the signed-in session, exactly as
plans/10a §3.7 will launch the real agent: the service's own token with the session id changed,
started suspended, a fresh job object. The agent logs what capture, the encoder, `SendInput` and
a named pipe do on the lock screen. The service is marked for deletion as soon as it starts, so
it disappears when it stops, even if the console that started it is closed. It stops on Enter or
after `--minutes` (default 30).

## What the probe does on its own

While the session is **locked** (and only then, never on a UAC prompt), about 3 s after the lock
screen appears the agent runs the **input test**, once per lock, for the first `--attempts`
locks (default 2):

1. presses Space from a thread attached to `Default` (the desktop that does not have input);
2. presses Space from a thread attached to the input desktop (`Winlogon`);
3. moves the mouse to the centre of the primary monitor;
4. presses Backspace four times (it clears a Space that went into the box);
5. types the **marker** (default `13579`) into whatever has focus;
6. presses Enter (not with `--no-enter`).

The first lock types with scan codes, as the host does. The second lock types with
`KEYEVENTF_UNICODE`. **Each test with Enter is one wrong sign-in attempt.** With a Windows Hello
PIN, Windows makes you wait after several wrong PINs in a row, so keep `--attempts` at 2 or
less, or use `--no-enter`.

A snapshot (BMP) is saved at every desktop switch and before and after each input-test step.
Snapshots show your screen and the lock screen (account name, picture). **Look through them
before you send the folder** and delete any that show something private.

## Before you start

* A **physical** Windows 11 PC, fully updated (Settings → Windows Update → no pending updates;
  the probe logs the build and update revision). A Windows 10 PC as a second run is welcome.
  Not over Remote Desktop: the probe follows the **console** session.
* An account with a **password**. If your account signs in with a **PIN**, run the steps once
  with the PIN and note it (the PIN box and the password box are different controls).
* Get `unlock-probe.exe`: either download it from the latest run of the **Build unlock-probe
  (U3.0 spike)** workflow on GitHub (Actions → the run → Artifacts → `unlock-probe`, a zip with
  the exe inside), or build it on a dev machine, from `native\spikes\unlock-probe`:

  ```bash
  cargo build --release
  ```

  This produces `target\release\unlock-probe.exe`. Either way, copy it to the test PC into a folder **only
  administrators can write**, for example `C:\Program Files\unlock-probe\`. The temporary service
  runs that file as SYSTEM, so a folder that any user can write would let any user swap it.
* Two consoles on the test PC: one **"Run as administrator"** and one normal.
* Note the clock time at each step below. The logs use UTC with microseconds.

## Steps

| # | Do | Watch for and note |
|---|---|---|
| 1 | Admin console: `"C:\Program Files\unlock-probe\unlock-probe.exe" run` | It prints the run's folder (`C:\ProgramData\ShareCtrlScreen\unlock-probe\<time>\`). Leave it open |
| 2 | Normal console: `"C:\Program Files\unlock-probe\unlock-probe.exe" pipe-client` | Copy its output into the results (question 6) |
| 3 | Wait 10 s. Press **Win+L**. Touch nothing for 30 s | Does the lock-screen picture lift by itself (Space)? Do dots appear in the password/PIN box (marker)? After Enter, does Windows say the password or PIN is incorrect? |
| 4 | Sign in yourself as usual | |
| 5 | Repeat steps 3–4 (the second test, Unicode typing) | Same as step 3 |
| 6 | Press Win+L and touch nothing until the **display turns off** (60 s by default when locked), then wait 30 s more. Wake it with the mouse and sign in | The time the display went off and came back |
| 7 | Open something that asks for elevation (Start → type `cmd` → Run as administrator). Leave the prompt up 10 s, then click **No** | The probe types nothing here |
| 8 | Press **Ctrl+Alt+Del**, wait 10 s, click Cancel | |
| 9 | Secure screen saver: Control Panel → "Change screen saver" → "Blank", wait **1** minute, tick **"On resume, display logon screen"**, OK. Touch nothing for 90 s, then move the mouse and sign in. Put the screen saver setting back afterwards | |
| 10 | Press **Enter** in the admin console | It prints "probe stopped". Running `sc query ShareCtrlScreenUnlockProbe` afterwards says the service does not exist |
| 11 | Look through `snapshots\`, delete anything private, then send the run's folder (`service.log`, `agent.log`, `snapshots\`) and your notes | |

### Optional: the definitive unlock (question 1)

Dots and an "incorrect" message show that typed characters reached the box and were submitted.
To see a SYSTEM process actually **unlock** the PC, use a **throwaway local test account**,
never a real one: the marker is on the probe's command line while it runs.

1. Create a local account, for example `probetest`, with a password of lower-case letters and
   digits only (for example `probe2468`; set no PIN for it). Sign in to it.
2. From an admin console (Run as administrator, giving an administrator's credentials):
   `unlock-probe.exe run --marker probe2468 --attempts 1`
3. Win+L, touch nothing for 30 s. **Does the desktop come back by itself?**
4. Enter in the admin console. Sign out, delete the `probetest` account.

## How each question is read

Lines are in `agent.log` unless marked `service.log`. Each line the probe writes for a
question starts with `U3.0 item N`.

| # | Question (plan 10 §4 U3.0) | Answered by | Yes means |
|---|---|---|---|
| 1 | Does the lock screen accept a password typed by a SYSTEM process in the session? | Steps 3, 5 (and the optional unlock); snapshots `lock1-4-after-typing-marker`, `lock1-5-after-enter` (and `lock2-*`); lines `U3.0 item 1` | Dots appear in the box and Enter gives "incorrect" (or the optional test unlocks). Dots that do not appear while `SendInput inserted 10 of 10 events` is logged is the silent refusal of plan 10 §8 row 17: **no** |
| 2 | With Winlogon up, can the host create the hardware encoder, and does an earlier encoder keep encoding? | `U3.0 item 2` lines after each switch to `Winlogon`; the `stats on Winlogon` lines (`long-lived encoder: N ok … 0 errors`) | "a new encoder created on Winlogon: hardware", that encoder encodes its 30 frames, and the long-lived encoder's stats on `Winlogon` show frames encoded with no errors. A `tracing:` line saying the hardware encoder failed and `SOFTWARE` is a "no" for hardware |
| 3 | Does Desktop Duplication work from SYSTEM on the input desktop? With the display off: fails, or nothing? | `U3.0 item 3` lines (`duplication re-created on Winlogon … ok`), `stats on Winlogon` with frames or pointer-only frames above 0, and the `switch*-Winlogon` snapshot showing the lock screen; for step 6 the stats lines between the display going off and coming back | Frames on `Winlogon` (a still lock screen may give pointer-only frames alone; the snapshot is what counts). While off: `frames 0 … timeouts ~50` is "delivers nothing"; `errors` with a logged error is "fails" (note which error) |
| 4 | Does `SendInput` from that thread reach Winlogon, and where does it go from a thread on another desktop? | `U3.0 item 4` lines; snapshots `lock*-2-after-space-from-default` and `lock*-3-after-space-from-input-desktop`; `GetCursorPos` | Space from the input-desktop thread changes the screen (snapshot 3 against 2). Whether Space from the `Default` thread changed anything (snapshot 2 against 1), and what `SendInput` returned there |
| 5 | Does the service's lock event come before or after the input desktop becomes `Winlogon`, and what does the lock state read then? | `service.log` `session event SESSION_LOCK … delivered at T1` against `agent.log` `input desktop Default -> Winlogon` at T2 and `lock state unlocked -> locked` at T3; the same for `SESSION_UNLOCK` | The order of T1, T2 and T3 and their gaps, for lock and unlock. Note whether the lock state is ever `unknown` or `query failed` |
| 6 | Does `GetNamedPipeServerSessionId` work on a client handle? | `U3.0 item 6` in `agent.log` (the agent on itself) and the `pipe-client` output of step 2 | "ok, session N" where N is the agent's session (also printed by `pipe-client`). Note the **pipe owner** too: `S-1-5-18` (LocalSystem) or `S-1-5-32-544` (Administrators). The host's owner check (10a §3.4) depends on which one it is |
| 7 | Can the agent be the first process of a fresh job object created by the service? | `service.log` `U3.0 item 7` | "assignment ok" |
| 8 | What does a secure screen saver look like to the agent? | Step 9: the `input desktop … ->` lines (desktop name), the `U3.0 item 3` lines and snapshots while it is up | The desktop's name (expected `Screen-saver`), whether duplication works on it, and whether the lock screen follows on resume |

A line `following the input desktop failed` repeated on the `media` thread means `SetThreadDesktop`
refused a thread that already owns a device. That is a finding for U3.1 (the agent would need its
capture thread to stay free of windows), not a probe fault: report it.

## Results

Fill in one table per PC (and per sign-in kind, PIN or password). Windows version is the first
line of `agent.log`.

| PC / Windows (build.UBR) / PIN or password | | | |
|---|---|---|---|
| # | Answer | Evidence (log lines, snapshot names) | Notes |
| 1 | | | |
| 2 | | | |
| 3 | | | |
| 4 | | | |
| 5 | | | |
| 6 | | | |
| 7 | | | |
| 8 | | | |
