# 10 — Remote unlock: the lock screen, UAC prompts and the sign-in screen on Windows

Written 2026-11-27 against `main` @ `0091c93` (v2.3.3). Read-only research of the Windows
service, the `elevation` crate, the capture and input adapters, the host media loop and the
control protocol; every claim cites `file:line` (paths relative to `native/` unless they start
with `plans/`, `pans/`, `docs/`, `README.md` or `CLAUDE.md`). Structure, contracts and flows are
in [10a](10a-STRUCTURE-AND-FLOWS.md). Nothing here is built yet.

**Revision 2**, after the design review of the same day (§7). The review changed the trust
model, the phases and several contracts; §2–§6 below already include its results.

**Revision 3**, after Microsoft's documentation was read for every Windows claim the design
makes (2026-11-27, §8). The reading confirmed most of them, contradicted one contract (how the
service hands the agent its control channel) and added constraints; §9 lists the changes, which
are already in [10a](10a-STRUCTURE-AND-FLOWS.md). What the documentation does not say is listed
in §8 as device-only and is answered by the U3.0 spike or a phase checklist.

## Progress

| Step | What | Status |
|---|---|---|
| S | This plan + structure ([10a](10a-STRUCTURE-AND-FLOWS.md)), adversarial review folded in, Microsoft references read | **in progress**: plan and 10a written, review folded in (§7), Microsoft references read and folded in (§8, §9); 10a revised after U3.0 and its second adversarial review (2026-12-16, 18 findings) folded in (10a §9); D3, D7 and D8 answered by the owner (2026-12-16, §5); follow-ups F1, F3 and F4 answered (2026-12-17) and fixed (§10). Open: F7 (§10), and S6's own decisions (D4, D6) |
| U1 | The viewer is told what the host's screen is doing | **complete** (`b6053f0`; review fixes `61cc9b1`, `832fe60`; CI fixes `5b1021a`, `9ae8e4a`, `26b4207`, `fce6796`; reviewed independently in two rounds, the keyframe rule in a third; CI green on Windows, macOS and Linux at `fce6796`), **device-pending**: [checklists/UNLOCK-U1.md](checklists/UNLOCK-U1.md). Nothing of it has run on a Windows device; its known gap, §10 F3, is fixed in `b9dded1` (device-pending: checklist §1 step 6). As built: §4 U1 |
| U2 | Service: session events; a sign-in no longer waits out the launch delay | **complete** (`b7d4787`, review fixes `0c31f97`; reviewed independently; CI green on Windows, macOS and Linux at `7884dd6`), **device-pending**: [checklists/UNLOCK-U2.md](checklists/UNLOCK-U2.md). The Windows half has run in CI's tests only, never as a service on a device. As built: §4 U2 |
| U3 | The agent: the lock screen of a signed-in user | **U3.0 spike in progress** (`native/spikes/unlock-probe`, `3788d53`; built in CI, `73dacfb`): runs 1–3 on one PC (§4 U3.0): **a SYSTEM process in the session unlocked the PC by typing the password** (item 1, yes); SYSTEM captures `Winlogon` with a new device per desktop switch; items 4–7 answered, item 2 answered for a SYSTEM process (the host's own encoder on a locked machine is checked in U3's checklist); the hardware encoder's failure on this PC was a bug of ours, fixed (`e0f9274`). **Open:** the display off (item 3) and the secure screen saver (item 8). 10a is revised for the findings (curtain on `Default`, settle window, a device per desktop, refused input, the pipe's session check), and its adversarial review (18 findings, 3 blockers, all accepted) is folded in (10a §9); U3.0 items 9 and 10 answered by `unlock-probe host-test` (runs 4 and 5): the host's input reaches the curtain (a key lifts it, a mouse move does not); after a lock the host's capture does not come back on its device with today's `reinit` but does at once when the old duplication is released first; and the lock's first frame-request error is `DXGI_ERROR_INVALID_CALL`, which ends the host's stream today. All three are U3.1b; D10 (the new-device fallback): not now (owner, 2026-12-16): [checklists/UNLOCK-U3.0.md](checklists/UNLOCK-U3.0.md). **U3.1b complete** (`0d6fdef`); its re-duplication (b) **verified on one PC** by `host-test` run 6 (§4 U3.0), and (a) and (b) **in the app** on the same PC with a viewer connected (app.log of 2026-12-17, §4 U3.1b); (c) was not needed there, so it is shown by its loopback test only. Nothing of U3.1, U3.1c, U3.2 or U3.3 is built. As built: §4 U3.0, §4 U3.1b |
| U4 | Ctrl+Alt+Del and Lock | not started |
| U5 | UAC prompts | not started |
| S6 | Structure and review for the sign-in screen | not started |
| U6 | The sign-in screen with nobody signed in | not started |
| Final | Whole-feature review, merge, release | not started |

## 1. What the owner asked for (2026-11-27)

- "When I connect to a Windows computer that's locked, it just shows a black screen and I can't
  unlock it." The remote computer must be unlockable through ShareCtrlScreen.
- Scope, chosen from three options: the **lock screen** of a signed-in user, **UAC prompts**, and
  the **sign-in screen** when nobody is signed in (after a restart or a sign-out), in phases.
- Controlling the lock screen is **on by default** for an installed host, with a setting on the
  host to turn it off.
- The approved outline also had a "Lock remote computer" action next to Ctrl+Alt+Del.

This matches decision #8 (`plans/00-DECISIONS.md:15`): lock screen in scope on every OS, the
sign-in screen on Windows only. This plan covers Windows. The macOS and Linux lock screens stay
with their own tasks (`plans/checklists/M1.md:74-77`).

## 2. Where we are today (facts the design must respect)

1. **The host is the user's process.** The service asks for the signed-in user's token and starts
   `sharectrl.exe` with it (`service/src/main.rs:305-315`) on `winsta0\default`
   (`crates/elevation/src/session.rs:82`). The only addition is the UIAccess flag; the host stays
   the same user at the same integrity level (`crates/elevation/src/uiaccess.rs:10-13`,
   `:234-256`). Nothing runs as SYSTEM inside the user's session.
2. **The lock screen, the sign-in screen and UAC prompts are on the Winlogon desktop.** A user
   process cannot open it, and UIAccess does not help (`uiaccess.rs:56-59`, `pans/04` §8b
   lines 448-451). The desktop follower that would attach to it exists
   (`crates/elevation/src/desktop.rs:38-68`) and is called by the capture thread
   (`crates/platform-windows/src/adapters.rs:260-274`) and the injector (`adapters.rs:769`), but
   it runs in the user's process, so `OpenInputDesktop` is refused.
3. **Capture retries forever and sends nothing.** Both `AccessLost` and `AccessDenied` become
   `CaptureError::Lost` (`adapters.rs:69`). Mid-session the host loop calls `reinit`, sleeps
   250 ms and tries again without limit (`crates/engine/src/media/host.rs:790-803`). Connecting
   while already locked never leaves `open_capture` (`host.rs:296-345`), so no encoder is created
   and no frame is ever sent.
4. **The viewer is not told.** No host-state message exists: `ControlMsg` has `perm`, `bye`, `kf`,
   `vpause`, `vresume`, `cur`, `vsize`, `ping`, `pong`, `clip`, `curshape`, `displays`, `seldisp`,
   `popout`, `popclose`, `itgt` (`crates/protocol/src/control.rs:10-126`). The viewer reveals its
   surface once its decoder exists (`crates/engine/src/media/viewer.rs:66-69`) and the renderer
   clears to black (`crates/render/src/lib.rs:345-348`). That is the black screen. A session that
   was connected before the lock shows its last frame instead.
5. **Input is dropped without a trace.** `let _ = self.desktop.follow();` (`adapters.rs:769`)
   discards the refusal, and the `SendInput` results are not checked
   (`crates/input/src/lib.rs:100`, `:218`). Events go to the desktop the thread was already on.
6. **Ctrl+Alt+Del cannot be sent.** No `SendSAS` call and no wire message exist. The platform hint
   says it "can never be captured" (`crates/platform-windows/src/lib.rs:138-140`), which is true
   for capturing on the viewer and says nothing about sending it to the host.
7. **Nobody signed in means no host.** `WTSQueryUserToken` fails, the launch is retried with a
   doubling delay up to 300 s (`service/src/main.rs:287-290`, `service/src/supervise.rs:28-33`).
   The delay resets only when the session id changes (`supervise.rs:86-90`), so a sign-in that
   keeps the same session id can leave the machine without a host for up to five minutes. Read
   from the code, not observed.
8. **The service reacts to nothing but stop.** It registers `RegisterServiceCtrlHandlerW`, accepts
   only `SERVICE_ACCEPT_STOP` (`service/src/main.rs:177`, `:187-191`, `:197`) and polls the active
   console session every 2 s (`main.rs:279`, `:300`). Lock, unlock, sign-in and sign-out are not
   events for it.
9. **There is no channel between the service and the host.** The service passes flags
   (`main.rs:245-251`); the host reads the service's state (`app/src/updater.rs:177-183`).
   `pans/04` §8b line 485 calls for "Service ↔ engine IPC over a named pipe"; it was never built.
10. **The documents disagree with the code and with each other.**
    - `README.md:35` says the service "reaches the lock screen and UAC prompts";
      `docs/FIRST-RUN.md:24-26` adds the sign-in screen; `README.md:132` says the secure desktop
      is out of reach; `README.md:140` says "SYSTEM + desktop-follow" for the lock screen.
    - `README.md:141` says the login window works. `crates/platform-windows/src/lib.rs:141` sets
      `login_screen_supported: true`, which hides the note "someone must sign in on this machine
      before you can connect" (`app/ui/settings.js:33`, `app/ui/index.html:411-414`).
    - The same claim is in `CLAUDE.md:53`, `native/README.md:97`,
      `app/installer-hooks.nsh:57-58` and the header of `crates/elevation/src/lib.rs:1-2`.
    - `plans/checklists/W8.md:63` expects "Clicking a UAC prompt on H from B still works". The
      code gives no path for that.
    - `plans/05-TASKS.md:240-242` says the capability "is tracked separately". No task tracks it.
11. **What already works and must keep working.**
    - The capture frame is a D3D11 texture on the device the encoder was built from
      (`adapters.rs:333-342`, `media/host.rs:422`).
    - The host loop recovers from `Lost` by `reinit`, a re-read of the size and a forced keyframe
      (`host.rs:790-819`). The size is re-read only there (`host.rs:813-817`).
    - Input is injected only while the session has control
      (`crates/engine/src/session/driver.rs:1044-1052`).
    - A host→viewer message an old viewer does not know is ignored (`control.rs:83`, `:89`).
12. **One host session, several captures.** A host serves one viewer at a time
    (`crates/engine/src/sessions.rs:266`, `crates/engine/src/session/registry.rs:170`). That one
    session can hold several capture objects at once: a monitor switch creates the new capture
    while the old one is alive (`media/host.rs:496-497`), and every pop-out stream opens its own
    on its own thread (`host.rs:396`).
13. **A paused stream does not capture.** A background tab's main stream skips `acquire`
    altogether (`host.rs:660-663`).
14. **Approval needs a person.** In `approve` mode the host's prompt auto-denies after 30 s
    (`pans/00-OVERVIEW-AND-PROTOCOL.md:193-195`). A locked machine has nobody to click Allow, so
    reaching one needs `password` mode (`pans/00:26-32`) or a session that was already connected.

## 3. Target design

### 3.1 A SYSTEM agent in the user's session, used only for the secure desktop

The service starts a second process next to the host: the **secure-desktop agent**, running as
LocalSystem inside the console session. It is the "SYSTEM-context capture/inject helper" of
`pans/04` §8b (lines 480-484). It captures the secure desktop, injects input into it, and asks
the service for Ctrl+Alt+Del. It never talks to the network and has no notion of a remote
session; the host stays the one place that knows who is connected and with which permission.

On the normal desktop the host captures and injects exactly as today. The host asks for the
agent only after `OpenInputDesktop` was refused, so the verified path (W8) is not touched.

### 3.2 Who the agent trusts: nobody in the user's session

The host is a medium-integrity process of the signed-in user (fact 1). Any other program running
as that user can read its memory, copy its handles or load code into it. So the design assumes:

> **Whatever the host can ask of the agent, any program running as the signed-in user can ask.**

The checks on who connects to the pipe keep honest mistakes and other accounts out. They are not
a defence against the user's own programs, and nothing in this plan claims they are. What the
agent will do is therefore decided **on the SYSTEM side**, by the state of the machine:

| The secure desktop is up because… | What a same-user program could gain | The agent |
|---|---|---|
| The session is **locked** | The lock screen's picture; typing guesses; restart from the power button. Unlocking still needs the password | Serves it (U3). The user's own setting can turn this off (a preference, not a protection) |
| A **UAC prompt** or the Ctrl+Alt+Del screen is up in an **unlocked** session | On an administrator's account: approving its own elevation with one click, which removes what UAC does | Refuses unless an **administrator** enabled it for the machine (U5, decision D7) |
| **Nobody is signed in** | — (no user programs run) | Not used; see §3.8 |

One cost remains by construction: the Windows password a controller types travels through the
user-level host on its way to the agent, where the user's own programs could read it. Windows
normally keeps that password away from user programs. The alternative that avoids it (the whole
engine as SYSTEM) puts the network stack in a SYSTEM process instead. This is stated in the
README's limits when U3 ships.

### 3.3 The pipe

One named pipe per console session, served by the agent, with a **random name** the service
publishes where only SYSTEM can write and users can read. Only SYSTEM and that sign-in session
(its logon SID, so not the same user signed in elsewhere) may open it; remote clients are
refused. The host accepts a pipe only if the pipe object is owned by SYSTEM (§8 rows 19, 20).

Messages are small JSON documents with a length prefix and a version. The agent parses input from
a less privileged process: every message has a size limit, and a malformed, unknown or
out-of-state message closes the connection. Both ends use overlapped I/O with one writer thread,
and nothing on the host's transport thread ever waits for the pipe.

### 3.4 Frames

The agent copies changed regions of the captured desktop into a shared-memory section and tells
the host which rectangles changed. The host copies them into a texture on its own D3D11 device
and hands that texture to the encoder, so the encoder path is today's. The agent does not write
the next frame until the host has acknowledged the last one, and never reads the section back.
Shared memory was chosen over shared GPU textures by the review (D5): the lock screen changes
little, and shared memory has none of the cross-process GPU failure modes.

### 3.5 One capture object for the engine

In `platform-windows` a wrapper implements `ScreenCapture` over two sources: the existing
duplication for the normal desktop and an **attachment** to the agent for the secure desktop.
Every change of source, and every change of size, reaches the engine as `CaptureError::Lost`, so
the handover is the reinit-then-keyframe path the engine already has (fact 11). Each capture
object has its own attachment, so a monitor switch and pop-out windows work on the lock screen
like the main picture (fact 12).

This needs the duplication to be creatable later than its device (`capture::Duplicator::new`
creates both, `crates/capture/src/lib.rs:140`); that split is a refactor with no behaviour change
and lands first. Whether the hardware encoder can be created and keeps encoding while the
Winlogon desktop has input is unknown; **U3 starts with a device spike** that answers it before
the rest of U3 is built.

### 3.6 Telling the viewer

A new host→viewer message `hstate` says what the host's screen is: `normal`, `secure` (a secure
desktop, streamed through the agent) or `blocked` (a secure desktop that cannot be shown, with
the reason). While `blocked`, the viewer hides the video and its pop-outs, drops the frame it was
holding, and shows a message in the tab. This ships first and is useful alone: it turns today's
silent black screen into an explanation. `hstate` is sent only to a viewer that asked for it in
its capabilities.

### 3.7 Ctrl+Alt+Del and Lock

Two viewer→host messages, `sas` and `lock`, each offered only to a host that advertises it and
honoured only for a session with control. `sas` goes host → agent → service, and the service
calls `SendSAS`; the result returns to the viewer asynchronously. `lock` locks the host's
session; a host advertises it only in `password` mode, because locking an `approve` host would
leave nobody able to approve the next connection.

On current Windows the lock screen does not need Ctrl+Alt+Del: a key press or a click dismisses
it and the password box appears. `sas` is for machines whose policy requires it.

### 3.8 The sign-in screen (U6)

With nobody signed in there is no user, no user host and no user profile, so something must run
without a user and answer for the machine. That is a larger design than the agent and has its own
structure and review step (S6). The review fixed three constraints for it now:

- The profile that says which address and password answer at the sign-in screen is machine-wide.
  **Writing it needs an administrator's consent**, never a request from a user-level process.
- **A session that began at the sign-in screen never continues into another account's desktop.**
- S6 must compare a low-privilege pre-login process that uses the agent against putting the
  engine and its network stack in a SYSTEM process, and justify the choice.

### 3.9 Policies

- **Permission.** Typing on the lock screen needs control, exactly like typing on the desktop.
  A view-only viewer does not see secure screens; it sees the curtain (D8).
- **Setting.** `allowLockScreenControl`, default on (D2). Off: the host never uses the agent.
- **Credentials.** ShareCtrlScreen never stores, caches or types Windows passwords by itself. Key
  events are never logged, on any side, at any log level.
- **Honest limits.** A UAC credential prompt still needs credentials. Protected content stays
  black. A portable host has no agent. A remote desktop (RDP) session is not the console and is
  not covered.

## 4. Phases (each ships on its own)

Sizes: S ≤ 1 day, M 2–4 days, L 1–2 weeks. Every phase passes the lane gates on Windows and WSL,
the macOS compile check and the loopback suite, and writes its device checklist
(`plans/checklists/UNLOCK-<phase>.md`). Tests that need the installed service follow the
`SCT_*_REQUIRED` convention with `SCT_AGENT_TESTS_REQUIRED`.

```
S ─┬─► U1 ─┬─► U3 ─┬─► U4 ─┬─► S6 ─► U6 ─► Final
   └─► U2 ─┘       └─► U5 ─┘
```

### S — Structure and review (S)

This plan and [10a](10a-STRUCTURE-AND-FLOWS.md); the adversarial review folded in (§7); the
Microsoft references of §8 read and cited; D3, D7 and D8 answered by the owner.

### U1 — The viewer is told (M)

- Deliverable: `ScreenState` in `platform-api`; `hstate` and the viewer capability in `protocol`;
  the host loop sends it on change and while it waits in `open_capture`; `DdaCapture` reports
  `Blocked(NotSupported)` after a refused attach; the viewer hides the video and pop-outs, drops
  its held frame and shows the message. Dropped input is logged once per outage, never per event.
  `login_screen_supported` becomes `false` until U6. Every document of fact 10 says what is true.
- Tests: serde round trips (an old viewer never receives `hstate`); a mock capture that stays
  lost; a loopback test that the viewer receives `blocked` and then `normal`.
- Acceptance: a locked host shows "The remote computer is locked" on the viewer within 2 s, and
  the picture returns by itself after a local unlock.
- **As built** (merged to `main` in PR #35, released in 2.3.4; device-pending:
  [checklists/UNLOCK-U1.md](checklists/UNLOCK-U1.md)):
  - `platform-api`: `ScreenState` / `SecureKind` / `BlockReason` and
    `ScreenCapture::screen_state` (default `Normal`) as 10a §3.1, plus `ScreenAccess`: the one
    rule for `Blocked` — the last attempt to get a picture decides (one that got a picture is
    `Normal`; a failed one is `Blocked` only when refused). The mock has
    `MockCaptureConfig::outage` (`MockOutage { at, failed_reinits, refused }`, `u32::MAX` = stays
    lost; it reports by `ScreenAccess`, so the refusal is given as a `BlockReason` rather than a
    whole `ScreenState`) and, beyond 10a, `MockPlatform::capture_refusals` (`create_capture`
    refused with `Lost` *n* times) and `MockPlatform::outage_on` (the outage on one display).
  - `protocol`: `ControlMsg::HostState { screen, kind, why }`, `HostScreen` (an unknown value
    parses as `normal`), the `kind` / `why` words in `control::hstate`, `Caps::hstate` (omitted
    when false).
  - Host (`engine/src/media/host.rs`): the screen state is the session's (`SessionScreen` in
    `Shared::host_screen`, K13 as revised by the review): every stream records what its capture
    observed since it last acquired; the main stream decides while it runs, the pop-outs while it
    is paused. The transport thread alone takes each change and queues one `hstate`, only for a
    viewer that advertised it (`ViewerFeatures`, replacing the pop-out-only peer set in
    `lib.rs`). `open_capture`'s wait records `Blocked(NotSupported)` once, at the second refusal
    in a row. A dropped file's paste chord is skipped unless the session's state is `Normal`
    (`session/files.rs`).
  - Windows (`platform-windows/src/adapters.rs`): `DdaCapture` reports `Blocked(NotSupported)`
    while its last reinit failed after `OpenInputDesktop` was denied (`E_ACCESSDENIED`; any other
    failure stays `Normal`; a duplication that succeeds is `Normal`, by `ScreenAccess`). The
    capture's attach failures are logged per capture thread (across `open_capture`'s new
    captures) and the injector's per injector, when they start and end, never per retry or
    event. `login_screen_supported` is `false`.
  - Viewer: the driver turns `hstate` into `SessionEvent::HostScreen`, the ActiveGate hides the
    main video (`SessionView::set_host_blocked`), pop-outs are hidden and shown with it (and a
    pop-out opened while blocked waits), and `Shared::host_block` (an epoch shared with the
    pop-outs) makes every present loop drop the frame it holds, decode nothing until the next
    keyframe, and re-check before any present (K21). After the end of a block, a loop whose
    video is on screen asks for a keyframe if none has come within 300 ms. The keyframe rule
    was added after CI on macOS showed frames from before the lock arriving after `normal`
    (`9ae8e4a`); `video_from_before_the_lock_that_arrives_after_it_is_not_shown` reproduces it
    with a test hook that hands the last frames from before the lock to the media loop again
    after the lock is over.
  - App/UI: the TabManager keeps the state per tab (`hostScreen` in the snapshot, so detached
    windows have it) and emits `host-screen` (from `app/src/tabs.rs`, where viewer events go,
    rather than `bridge.rs`); the tab shows a card with words per `why` (generic for unknown
    values) under the session bar, and the `secure` badge by `kind`.
  - Docs of fact 10 corrected (README, docs/FIRST-RUN.md, CLAUDE.md, native/README.md, the
    installer hooks, `elevation`'s header, W8.md, 05-TASKS.md).
  - Before U3 a Windows host cannot tell its lock screen from a UAC prompt, so the
    `unsupported` card reads "The remote computer is locked" and its text names the prompt too.
  - Residual as built (§10 F3, since fixed in `b9dded1`): a keyframe from before the lock that
    is delivered only after `normal` is shown until the host's restart keyframe replaces it
    (delta frames are not: see the Viewer bullet). And when the restart keyframe arrives before
    `normal` on a screen that then stays still, the viewer's request for another is served only
    once the host's screen or pointer changes; until then the video area is black. Both remain
    with a host from before F3.
  - Unverified until the checklist runs: that `OpenInputDesktop` fails with access denied on
    the lock screen and UAC prompts and not in a disconnected session; the 2 s on a device;
    whether a re-shown native surface flashes its retained buffer (per viewer OS).

### U2 — Service: session events (S–M)

- Deliverable: `RegisterServiceCtrlHandlerExW` with session-change controls; the loop waits on
  them with the 2 s poll as fallback; a sign-in resets the launch delay (fact 7).
- Tests: the supervisor with session events, on every OS.
- Acceptance: on a device, signing in after the service has been failing to launch for several
  minutes brings the host up within 5 s. Independent of U1; it fixes something that affects users
  today.
- **As built (merged to `main` in PR #35, released in 2.3.4).**
  - `service/src/events.rs` (new, pure, tested on every OS): the control codes and HandlerEx's
    replies (`NO_ERROR` for stop, shutdown, session change and INTERROGATE,
    `ERROR_CALL_NOT_IMPLEMENTED` otherwise); the `WM_WTSSESSION_CHANGE` event values as
    `SessionChange`/`SessionEvent`; `Inbox`, the hand-off from the handler to the loop: a
    single-producer ring of atomics, a stop flag and `Thread::unpark`, so the handler never
    blocks, locks, allocates or logs. The loop's thread is registered as the waiter before the
    handler is, so no wake-up is lost.
  - `service/src/main.rs`: `RegisterServiceCtrlHandlerExW` accepting stop, shutdown and session
    change; the handler reports `STOP_PENDING` on stop or shutdown and wakes the loop, records
    session events (the notification is read only when its `cbSize` covers it); the loop waits on
    the inbox with a 2 s timeout instead of sleeping, so a stop is immediate and the poll stays as
    the fallback. The status handle is an `AtomicPtr` instead of a `static mut`. While no host
    runs, the loop asks for the console user's token (the first step of a launch) to learn
    whether someone is signed in; any failure means nobody yet (the error is undocumented).
  - `service/src/supervise.rs`: the supervisor knows whether a user is signed in
    (`Unknown`/`Absent`/`Present`). `follow`, `session`, `wants_user_check`,
    `user_arrived(now) -> Option<Arrived>`, `user_left`, `session_event`. While nobody is signed
    in no launch is attempted, so no delay builds up (one log line, not one per retry). A
    sign-in (token present after it was seen missing) drops a pending `Retry` (and a clean
    `Stopped`: the user signed out and back in) to `Wanted` and clears the failure count; a
    launch failing right after starts again from 2 s. A logoff event for the console session is
    `user_left`; a logon event only wakes the loop, and the token check that follows reports the
    sign-in, so event and poll are the same input in either order. Other sessions' events are
    ignored; lock, unlock and the rest are logged and drive nothing. Clean-exit rule, doubling
    backoff, cap, `STABLE_AFTER` and session-change relaunch unchanged; a transient 0xFFFFFFFF
    from `WTSGetActiveConsoleSessionId` was still a session change, as before (changed by F1,
    §10).
  - Microsoft docs read and cited in the modules' References: HandlerEx
    (<https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nc-winsvc-lphandler_function_ex>:
    "a service will only be notified of a user logon if it is fully loaded before the logon
    attempt is made", "avoid operations that might block, such as taking a lock", INTERROGATE
    returns `NO_ERROR`), RegisterServiceCtrlHandlerExW, SERVICE_STATUS, SetServiceStatus, the
    control-handler pages, WM_WTSSESSION_CHANGE, WTSSESSION_NOTIFICATION, WTSQueryUserToken,
    WTSGetActiveConsoleSessionId, system error codes. §8's row on
    `SERVICE_ACCEPT_SESSIONCHANGE` is confirmed from the docs; that the events arrive on a real
    machine is device-pending.
  - Device-pending: every step of [checklists/UNLOCK-U2.md](checklists/UNLOCK-U2.md), the 5 s
    acceptance first. The Windows half was type-checked and linted for
    `x86_64-pc-windows-msvc` only; it runs first in Windows CI.

### U3 — The agent: the lock screen of a signed-in user (L)

Built on a feature branch and merged when the whole phase passes, so no release ever ships an
agent that does nothing.

- U3.0 **Spike on a device, before anything else.** Each question is something Microsoft's
  documentation does not answer (§8). If any answer is no, U3's design returns to review before
  more is built.
  1. **Does the lock screen accept a password typed by a SYSTEM process in the session, on a
     fully updated Windows 11?** A Microsoft Q&A answer of 2026-11-24 (not documentation; §8
     row 17) says the January 2026 security updates make Windows authentication dialogs accept
     input only from "a physical keyboard, trusted UIAccess accessibility apps, or apps running
     elevated", and calls elevation "a temporary mitigation". This is the first question because
     a "no" ends the design of U3 as written.
  2. With the Winlogon desktop up, can the host create the hardware encoder on its device, and
     does an encoder created earlier keep encoding?
  3. Does Desktop Duplication work from a SYSTEM process in the session whose thread is attached
     to the input desktop? What does it do while the display is off (a locked console turns its
     display off after 60 s by default, so this is the normal case for flow 10a §5.3): fail, or
     deliver nothing?
  4. Does `SendInput` from that thread reach the Winlogon desktop, and where does it go when the
     thread is still attached to another desktop?
  5. Does the lock event the service receives arrive before or after the input desktop becomes
     `Winlogon`, and what does the session's lock state read at that moment (10a §3.5)?
  6. Does `GetNamedPipeServerSessionId` work on a client handle (10a §3.4)?
  7. Can the agent be the first process of a fresh job object created by the service (§8 row 6)?
  8. What does a secure screen saver look like to the agent (input desktop `ScreenSaver`)?
  9. *(added after run 1)* Does the shipped host, as the signed-in user on `Default`, capture the
     lock-screen curtain, and does its injected key or click lift it? (10a §5.1a, §5.2.)
  10. *(added after run 2)* Does the shipped host get frames back after a lock and unlock, on
     the device it already has? Its `reinit` duplicates again while still holding the lost
     duplication (`crates/capture/src/lib.rs:333`), against Microsoft's rule, and on the probe
     the same pattern never recovered. The host's `app.log` while a viewer is connected across a
     lock, the curtain and an unlock answers both; for a PC with no second computer to view from,
     `unlock-probe host-test` (added 2026-12-16) answers both as the user with the shipped
     `capture`, `elevation` and `codec` code: the host's follow, `Duplicator::reinit` and 250 ms
     retry across a lock, 10a §4.1's new-device fallback if the old device stays stuck, frames
     and a snapshot on the curtain, and a mouse move then Space injected on the curtain. It
     cannot show input with UIAccess (the service's host): a refusal there is not a "no" for
     that host.
  - **As built** (device runs: [checklists/UNLOCK-U3.0.md](checklists/UNLOCK-U3.0.md)):
    `native/spikes/unlock-probe`, a standalone crate outside the workspace that uses the shipped
    `capture` and `codec` crates unchanged. `unlock-probe run` (administrator) installs a
    temporary LocalSystem service, marked for deletion as soon as it starts. The service logs
    each session event with a timestamp taken in the control handler, and launches the agent as
    §3.7 of 10a specifies (own token, session id set, suspended, a fresh kill-on-close job:
    item 7). The agent polls the input desktop (10 ms) and the lock state (50 ms) (items 5, 8).
    It keeps one duplication and one encoder on one device across desktop switches and creates
    a second encoder on each switch (items 2, 3). It serves a pipe that it and `unlock-probe
    pipe-client` inspect from the client side (item 6). On each of the first `--attempts` locks
    (never on a UAC prompt) it presses Space from a thread on `Default`, then from one on the
    input desktop, moves the mouse, clears the box, types a marker (scan codes on the first
    lock, `KEYEVENTF_UNICODE` on the second) and presses Enter, with a snapshot after each step
    (items 1, 4). The checklist has an optional step that unlocks a throwaway account with its
    real password, the definitive answer to item 1. Cross-checked from Linux only
    (`cargo clippy --target x86_64-pc-windows-msvc -- -D warnings`); built on Windows in CI by
    `.github/workflows/unlock-probe.yml` (`73dacfb`), which gives testers the exe.
  - **Run 1** (2026-12-16, one PC: build 26300.10251, which reports itself as "Windows 10 Home"
    in the registry as Windows 11 does, 1920×1080, one adapter). Partial; what it shows:
    - Item 7: **yes**, the agent is the first process of a fresh job created by the service.
    - Item 6: **yes**, `GetNamedPipeServerSessionId` works on a client handle (the agent's own
      and the user's `pipe-client` both read session 1). The pipe's owner, created by SYSTEM
      with no explicit owner, is `S-1-5-32-544` (BUILTIN\Administrators), not SYSTEM: a SYSTEM
      token's default owner is Administrators. So the explicit SYSTEM owner of 10a K14 is
      required for the host's owner check (10a §3.4) to pass; it is not a nicety.
    - Item 5: on lock, the input desktop became `Winlogon` about 3–20 ms **before** the service
      received `SESSION_LOCK`; the lock state polled at the switch still read unlocked and read
      locked about 60 ms later (the service read locked when the event arrived). On unlock,
      `SESSION_UNLOCK` arrived 12–19 ms **before** the desktop went back to `Default`. While
      locked, `Winlogon` had input only briefly (0.3–1.3 s); then the input desktop was
      `Default` (the lock-screen curtain) for as long as nobody touched the PC (1 min 46 s in
      one lock), and `Winlogon` again when the PIN/password screen came up. **The locked
      session is mostly on `Default`**, and 10a §3.5's table gives the agent nothing to do on
      `Default` whatever the lock state. Who shows the curtain, and how the viewer gets from it
      to the password screen, is a question for U3's design review after the spike.
    - Item 4: `SendInput` from a thread attached to the desktop that does not have input fails
      with `ERROR_ACCESS_DENIED` and inserts 0 events (not silently lost). From a thread on
      `Winlogon` all events were inserted; what they did on screen is not yet known.
    - Item 2: the hardware H.264 encoder failed with `E_FAIL` as SYSTEM even on `Default`; the
      software encoder worked. Not yet known whether this PC refuses it to the user too.
    - Item 3: `DuplicateOutput1` failed with `DXGI_ERROR_UNSUPPORTED` (the probe was not
      per-monitor DPI aware v2; the app's manifest is) and the fallback `DuplicateOutput` was
      used. After the first desktop switch, re-creating the duplication on the same device
      failed once with `E_INVALIDARG` and then "succeeded", but every `AcquireNextFrame`
      afterwards failed (access lost or denied) for the rest of the run, also on `Default`
      after unlocking. So every lock snapshot showed the last desktop frame. Unverified cause:
      `capture::Duplicator::reinit` creates the new duplication while the old one is still
      held, and "already duplicating this output" is a documented `E_INVALIDARG` cause. This
      bears on U3.1 (one device across switches) and may bear on the shipped host's reinit.
    - Item 1: **not answered.** The first lock was unlocked 4.3 s after locking, before the
      test reached the password screen. **A probe bug:** v1 did not check the lock state
      during its test and typed the marker and Enter into the signed-in desktop. In the second
      lock the marker was typed while `Winlogon` had input; what it did is not known yet.
    - Item 8: not exercised.
  - **v2 of the probe** (`4ab6f01`), for run 2: re-reads the lock state before every input step and stops
    when unlocked; starts the test 5 s after the lock and presses Space on the curtain, then
    waits for the password screen and types nothing if it does not come; becomes per-monitor
    DPI aware v2 first and logs the adapters; recovers capture in rungs (same device, then a
    new device with everything on the old one dropped first, then a new thread) and logs
    which one brought frames back and after how long; counts lost, denied and other errors
    apart; marks a snapshot `-STALE` when no frame arrived since the switch; and adds
    `capture-test`, the same duplication and encoder run as the signed-in user.
  - **Run 2** (2026-12-16, the same PC with probe v2; it has two 1920×1080 monitors on an NVIDIA
    GeForce RTX 5060 and also an AMD integrated GPU; the account signs in with a password; the
    probe captures the first monitor only). What it shows:
    - Item 1: **a strong yes, not yet the definitive one.** On the second lock the test pressed
      Space on the curtain, the password box came up, and the test moved the mouse, cleared the
      box, typed the marker with `KEYEVENTF_UNICODE` (10 of 10 events inserted) and pressed
      Enter. Windows answered **"The password is incorrect. Try again."** (snapshot
      `lock2-5-after-enter`), so a SYSTEM process in the session reached the password box of
      an up-to-date Windows 11 and submitted it. Not shown: that the typed characters themselves
      went in. The snapshot meant to show the dots holds a frame from after Enter, and Windows
      also gives that answer for an empty box. Typing with scan codes was not tried: on the
      first lock the user signed in before the test started. The optional unlock with a
      throwaway account (checklist) settles both.
    - Item 3: **yes, with a new device on every desktop switch.** Duplication from SYSTEM showed
      the password screen and a UAC prompt on `Winlogon`. After every desktop switch,
      re-creating the duplication on the device in use failed (`E_INVALIDARG`, or "ok" and then
      `DXGI_ERROR_ACCESS_LOST` on every frame), and a new device with a new duplication worked
      at the first try: 15 of the 18 switches (the other 3 were followed by another switch
      within 300 ms). Frames came back 880–930 ms after the switch, nearly all of it the three
      same-device tries; a new device and duplication took about 20 ms. Two causes are mixed up
      here, and the run cannot tell them apart: the thread moved to another desktop after the
      device was created, and `capture::Duplicator::reinit` (`crates/capture/src/lib.rs:333`)
      creates the new duplication while the old one is still alive (the assignment drops the
      old one only after the new one is made). Either way, **U3.1's "one device across desktop
      switches" does not hold** on this PC: the agent needs a new device, and with it a new
      encoder, on each switch. Whether the shipped host is affected is not known: its thread
      never changes desktop (the attach to `Winlogon` is refused), and no fault after unlock
      has been reported. The display-off case was not exercised.
    - Item 2: the hardware H.264 encoder failed with `E_FAIL` on every one of 34 creations as
      SYSTEM, on `Default` and `Winlogon` alike; the software encoder encoded every frame with
      no error on both. Not yet known whether the user gets hardware on this PC
      (`capture-test`).
    - Item 4: `SendInput` from a thread on the desktop without input fails with
      `ERROR_ACCESS_DENIED` and inserts nothing, both from `Default` while `Winlogon` had input
      and the other way round. From a thread on the input desktop it works on both: a Space on
      the curtain (`Default`) brought up the password screen 51 ms later, and on `Winlogon` the
      mouse moved (`GetCursorPos` 960, 540) and Enter submitted the box.
    - Item 5: as in run 1, on all three locks and unlocks: the desktop switches to `Winlogon`
      6–8 ms before `SESSION_LOCK` is delivered, and `SESSION_UNLOCK` is delivered 12–17 ms
      before the desktop switches back.
    - Items 6, 7: as in run 1. Item 8 (secure screen saver): not exercised.
  - **Run 3** (2026-12-16, the same PC, probe v2, the checklist's definitive unlock with
    `--attempts 1`, so typing with scan codes as the host injects): **item 1 is yes.** On the
    lock, the test pressed Space on the curtain (the password screen came up 50 ms later),
    typed the 7-character password (14 of 14 events inserted; snapshot
    `lock1-4-after-typing-marker` shows seven dots) and pressed Enter at 20:56:47.241;
    `SESSION_UNLOCK` was delivered at 20:56:47.276 and the snapshot after Enter shows the
    signed-in desktop. The tester also saw the dots appear during run 2's Unicode typing, so
    both ways of typing reach the box. The January 2026 change reported in §8 row 17 did not
    stop a SYSTEM process in the session on this build (26300.10251).
  - **Item 2, answered by `capture-test`:** the hardware H.264 encoder fails with `E_FAIL` for
    the signed-in user too, so it is this PC, not the SYSTEM context or `Winlogon`. The PC has
    an NVIDIA GPU (the displays and the capture device) and an AMD integrated GPU. Likely
    cause, not yet verified: `codec::encode::enumerate_encoder_with`
    (`crates/codec/src/encode.rs:620`) activates the first hardware encoder `MFTEnumEx` lists,
    with no regard to the adapter of the capture device; on a PC with two GPUs that can be the
    other GPU's encoder. This affects the shipped host on such PCs (it encodes in software)
    and is outside plan 10: a separate fix. **Fix built** (`e0f9274`): the encoder asks
    `MFTEnum2` for the hardware encoders of the capture device's own adapter
    (`MFT_ENUM_ADAPTER_LUID`), tries each in turn, falls back to every hardware encoder when
    that list is empty or the call fails (the old behaviour), then to the software encoder;
    it logs the encoders it found and which one it uses, shuts every activated MFT down
    (`IMFActivate::ShutdownObject`, which it never did), and no longer leaks a reference to
    each listed MFT. **Verified on this PC** (2026-12-16, `capture-test` with
    the probe built from the fix): `MFTEnum2` listed "NVIDIA H.264 Encoder MFT" and "Microsoft
    AVC DX12 Encoder" for the NVIDIA adapter, the NVIDIA MFT opened, `encoder: hardware`, 0
    errors. So the cause was the adapter mismatch. Not yet checked: the W8 latency checklist
    on this PC with the hardware encoder, and other multi-GPU PCs (machine A of
    checklists/I5.md, whose NVIDIA MFT also failed, may be the same case). The decoder picks its
    MFT the same way (`crates/codec/src/decode.rs:585`); not changed, not reported broken.
  - **Run 4** (2026-12-16, the same PC, `unlock-probe host-test` at `36f04f8`, as the user, no
    viewer; the PC was locked before the test was ready, so the lock itself was not seen):
    - **Item 9, yes.** Capture: a duplication created on the curtain delivered 172 frames there.
      Input: a mouse move from this user process (no UIAccess) was inserted but did **not** lift
      the curtain; Space did, and the password screen (`Winlogon`) had input 42 ms later. So the
      host's own input reaches the curtain (UIAccess only adds reach), and what lifts it is a
      key, not a mouse move: 10a's viewer hint says "press a key".
    - **Item 10, no.** After the unlock, the host's `follow` worked and `Duplicator::reinit` on
      the same device reported success, but no frame came for 2 s (3061 reinits, each followed
      by a failing frame request); a new device delivered frames at once. This is what the
      SYSTEM probe saw in run 1, now for the host's own code. So the host after a lock needs
      U3.1b, and U3.1b needs 10a §4.1's new-device fallback unless releasing first is enough on
      the same device: `host-test` now tries that before the new device and logs every frame
      request error (run 5).
    - **New: a frame-request error that is neither "access lost" nor "access denied" ends the
      host's stream.** When the password screen came up over the curtain, the frame request
      returned `DXGI_ERROR_INVALID_CALL` (0x887A0001). `capture` maps it to `Error::Win`
      (`crates/capture/src/lib.rs:199`, and the metadata calls after `AcquireNextFrame` return
      any error that way), `platform-windows` to `CaptureError::Backend`
      (`crates/platform-windows/src/adapters.rs:101`), and the host loop **ends the stream** on
      it (`crates/engine/src/media/host.rs:1120-1123`). Not yet seen in the shipped host (the
      app's `app.log` would show `capture: windows: …` and no frames after), but nothing in the
      code stops it. U3.1b takes it on (below).
  - **Run 5** (2026-12-16, the same PC, `host-test` v2 at `1d83eab`, started unlocked, one lock
    and one unlock):
    - **The lock itself gives `DXGI_ERROR_INVALID_CALL` first, not `ACCESS_LOST`.** When
      `Winlogon` took input, the first failing frame request returned 0x887A0001; the same at
      the curtain → password screen switch. So the shipped host, on this PC, **ends its main
      stream at every lock** (run 4's finding, now for the lock itself). Not yet seen in the
      app's own `app.log`.
    - **With the host's `reinit` order, the same device never recovers; releasing first fixes
      it.** On the curtain (254 ms after the lock) and after the unlock, `reinit` reported
      success and every frame request then returned `ACCESS_LOST` (2966 and 3153 times in 2 s,
      a busy loop, with 2 and 19 `INVALID_CALL`s among them). Releasing the old duplication and
      duplicating again **on the same device** gave a frame at once, both times (0 ms and
      10 ms). So item 10 is: no with today's code, yes with U3.1b (b); the new device of 10a
      §4.1 was not needed.
    - Item 9 again yes: 195 frames on the curtain, its snapshot is the lock screen (picture,
      clock, a weather widget naming a city); a mouse move did not lift it, Space did (42 ms).
      The curtain shows what Windows' lock-screen settings put there (here: weather with a
      location), which a view-only viewer sees under D8.
  - **Run 6** (2026-12-16, the same PC, `host-test` built from U3.1b's `0d6fdef`, started
    unlocked, one lock and one unlock): **U3.1b (b) works on the device.** Three outages, all
    back **on the same device**, none given up:
    - the lock: `INVALID_CALL`, then `reinit` denied while `Winlogon` had input (the follow is
      refused); back 260 ms after it began, 1 ms after `Default` had input again (2 `reinit`s);
    - on the curtain, 8 ms later: one more `INVALID_CALL`, back after 6 ms and 1 `reinit`;
    - the password screen (Space lifted the curtain, 31 ms): `INVALID_CALL`, then `reinit`
      denied for the 2.7 s the password screen had input; back 49 ms after `Default` had input
      again, after 12 `reinit`s at the 250 ms pace (the 11 `ACCESS_LOST`s are the requests
      made while no duplication was held, as `0d6fdef` reports them).
    No busy loop (run 5: about 1500 `reinit`s a second). Item 9 again yes: 304 frames on the
    curtain; a mouse move did not lift it, Space did. What `host-test` does not show: the app's
    own mapping (a) and the engine loop's wait (c); those are W8 §5.3 in the app. The probe
    labels each recovery "after failing while the desktop was reachable" also when the follow
    succeeded only at the last attempt; the times above are read from the log, not the label.
  - **U3.0 outcome:** items 1, 4, 5, 6 and 7 are answered on one PC; item 3 is answered for the
    screen on, with the change below; item 2 holds the software path on this PC; the display-off
    case (item 3) and the secure screen saver (item 8) are not yet seen. Four findings change
    10a before U3.1 is built (10a revised 2026-12-16 and reviewed, 10a §9): a new device
    and encoder on each desktop switch (run 2, item 3); the locked session is mostly on
    `Default` (run 1, item 5); the pipe needs its explicit SYSTEM owner (run 1, item 6);
    `SendInput` from the wrong desktop fails loudly with `ERROR_ACCESS_DENIED` (item 4), which
    the agent can use to notice that it is on the wrong desktop.
- U3.1 (no behaviour change) `capture::Duplicator` splits device creation from duplication, so
  the agent can create a device per desktop (10a §3.5, K22); the `input` crate's keyboard hook
  moves behind a feature the agent does not enable; the handle leak in
  `InputDesktopFollower::follow` (`crates/elevation/src/desktop.rs:58`) is fixed.
- U3.1b (a fix to the shipped host, ships on its own with the W8 checklist re-run). Runs 4
  and 5 answered item 10 and found the stream-ending error. U3.1b: (a) a frame-request error
  other than "no such output" (`DXGI_ERROR_INVALID_CALL` included, from `AcquireNextFrame` or
  the metadata calls after it) no longer ends the stream: it is a loss the host recovers from
  like the others; (b) `reinit` releases the old duplication before it duplicates again on the
  same device, which run 5 showed brings frames back at once; (c) a loss right after a
  successful `reinit` no longer spins: the host loop waits its 250 ms before the next
  `reinit` (run 5: about 1500 reinits a second). 10a §4.1's new-device fallback is not needed
  on this PC; D10: not now (owner, 2026-12-16).
  **Complete** (`0d6fdef`). (b) verified on one PC: `host-test` run 6, built from this commit,
  came back on the same device after every outage of a lock and an unlock, within 50 ms of
  `Default` having input again, with no busy loop (§4 U3.0). **In the app** (the service's
  host, a viewer connected, AV1 on the RTX 5060; app.log of 2026-12-17): at the lock the host
  reported the screen blocked and had it back on the curtain 256 ms later; when the password
  screen came up the frame request failed with `DXGI_ERROR_INVALID_CALL`, logged once
  ("re-creating the duplication"), and **the stream went on**; the screen was blocked for the
  18.8 s of the sign-in and re-acquired on its own, the viewer asked for a keyframe and got it,
  and the session went on until the viewer closed it. No "lost again right after it was
  re-created" line. So [checklists/W8.md](checklists/W8.md) §5.3 passed on the host side;
  that the picture showed on the viewer is read from the log (the keyframe it asked for was
  sent), not reported from the viewer's screen. As built:
  (a) `capture::Duplicator` classifies every frame-request error (`frame_error`: `ACCESS_LOST`,
  `E_ACCESSDENIED`, the rest with its code; a frame without a resource is a loss too), and
  `platform-windows` maps all of them but a missing output to `CaptureError::Lost` (`frame_err`;
  creating a duplication keeps `capture_err`, where a real backend error still ends the stream),
  logging each distinct other error once until a frame comes back. A device that is really
  broken is not hidden: its `reinit` fails, which the host loop reports once and retries.
  (b) `Duplicator::reinit` drops the lost duplication before it duplicates again; if that
  fails, none is held and every request reports a loss until a `reinit` succeeds. The size is
  read once per duplication. (c) the host loop marks a successful `reinit` unproven until an
  `acquire` works; a loss in that state waits `REINIT_RETRY` (250 ms, also the wait after a
  failed `reinit`) and is logged once, with its recovery. Tests: the classification
  (`capture`, `platform-windows`), the mock's new `MockOutage::relost` and shared
  `reinit_count`, and the loopback test
  `a_capture_lost_again_after_each_reinit_is_retried_at_the_loops_pace` (8 re-creations lost at
  once take ≥ 1.9 s; without (c) they took 263 ms and the test fails). `unlock-probe host-test`
  waits the same way, so it measures the fixed host.
  `Duplicator::reinit` (`crates/capture/src/lib.rs:333`) creates the new duplication before the
  lost one is released, which breaks Microsoft's rule (after `DXGI_ERROR_ACCESS_LOST` "the
  application must release the IDXGIOutputDuplication interface and create a new" one; "already
  duplicating this desktop output" is an `E_INVALIDARG` cause). U3.1b releases first. U3.0 item
  10 says how much the current order costs today and, if the host's device itself does not
  recover, whether U3.1b also takes 10a §4.1's fallback (a new device, and the engine rebuilding
  the encoder on it). *Corrected by the review (10a §9 item 8):* the revision also claimed that
  `create_device` uses "the default adapter" and so cannot capture a monitor on a second GPU. In
  fact every path uses adapter 0 consistently (`displays.rs` lists only `EnumAdapters1(0)`'s
  outputs, `adapters.rs:309` duplicates on adapter 0, and `D3D11CreateDevice(NULL)` uses that
  same first adapter), so device and output always match; monitors on a second GPU are never
  listed at all. That is a missing feature, not a bug of this path: §10 F6.
- U3.1c (no behaviour change) The injector reports what `SendInput` inserted (today
  `crates/input/src/lib.rs:100` and `:218` ignore it) and the held-key ledger and the forwarding
  seam move into `platform-windows` behind today's single route (10a §3.8), so U3.3 adds a
  route and not a refactor.
- U3.2 The pipe (`agent-ipc`, `elevation::pipe`), the agent's launch and supervision. Its
  checklist repeats U3.0's pipe checks with the production flags (10a §9 item 16) and checks
  `--stop-service` ending a leftover agent (SeDebugPrivilege, 10a §3.7).
- U3.3 The agent's capture and input **while the session is locked**, with the settle window,
  a device per desktop and refused input handled (10a §3.5, K22–K24); the wrapper and the
  forwarding injector; the held-key ledger; `hstate secure`; the setting.
- **Gates.** U3.0 items 9 and 10 (`unlock-probe host-test`, or the shipped host's `app.log`
  across a lock) are answered
  before U3.1b and U3.3 are built; item 8 (the secure screen saver) before U3.3, with its row of
  10a §3.5. U3.1 and U3.2 do not wait.
- **Branches.** U3.1, U3.1b and U3.1c change nothing a user sees except U3.1b's fix, so each
  merges to `main` when its gate passes. U3.2 and U3.3 are built on a feature branch and merge
  together, so `main` never has an agent that is launched but does nothing, or the other way
  round.
- Tests: the wrapper's state machine against a fake agent; framing and limits (oversized,
  truncated, unknown, wrong version, out of state); attachment ids and late answers; the held-key
  ledger across source changes; the engine loopback with a mock that changes source.
- Acceptance: lock the host, see the lock screen and then the curtain, lift the curtain, type
  the password or PIN, arrive on the desktop, in one session without reconnecting; no UAC
  message flashes at the lock or the unlock. The same when connecting to an already locked
  host in password mode, with its display asleep. Win+L from the viewer leaves no key stuck.
  Clicks land right on a scaled second monitor. A UAC prompt still shows `blocked`, also when it
  was pending behind the lock (10a §9 item 1). Latency on
  the normal desktop is unchanged against the W8 checklist.

### U4 — Ctrl+Alt+Del and Lock (S)

- Deliverable: `sas`, `lock` and the result message; the two `HostCaps` flags; the viewer
  actions; `SendSAS` in the service; the policy handling of D3.
- Acceptance: on a machine that requires Ctrl+Alt+Del to sign in, the action brings up the
  password box; where an administrator forbids software Ctrl+Alt+Del the viewer is told so; Lock
  is not offered by a host in `approve` mode.

### U5 — UAC prompts (M)

- Deliverable: the machine-wide switch an administrator sets (D7), read by the agent; the agent
  serves the secure desktop of an unlocked session when it is on; `hstate` says which kind of
  screen it is; the README's limits and the stated risk.
- Acceptance: with the switch on, a consent prompt and a credential prompt are visible and usable
  from the viewer, and a prompt that appears and is dismissed locally in under a second leaves the
  session running. With it off, the viewer sees `blocked` with the reason.

### S6 — Structure and review for the sign-in screen (S)

10a §8 completed under the three constraints of §3.8, reviewed adversarially; D4 and D6 answered.

### U6 — The sign-in screen (L)

- Deliverable: per S6.
- Acceptance: restart the host, connect from the viewer without anyone touching it, sign in,
  work. Sign out and connect again. With the option off, the machine is unreachable until someone
  signs in and the settings say so.

### Final (S)

Whole-feature review, the README status table, version bump, release.

## 5. Decisions

| # | Question | Decision |
|---|---|---|
| D1 | Scope | Lock screen + UAC prompts + sign-in screen, in phases (owner, 2026-11-27) |
| D2 | Default for the lock screen | On by default, a host setting turns it off (owner, 2026-11-27). The setting is the user's preference; it does not protect against the user's own programs (§3.2) |
| D3 | Windows may refuse software Ctrl+Alt+Del unless a machine policy allows it. May the service change that policy? | **Yes** (owner, 2026-12-16), as recommended: only for the moment of sending, then the previous value is put back; if an administrator set the policy explicitly, it is left alone and the viewer is told |
| D4 | Which identity answers at the sign-in screen? | **Open, in S6.** Fixed by the review: an administrator must consent to setting it |
| D5 | Shared memory or shared GPU textures for the agent's frames? | Shared memory (design review, 2026-11-27) |
| D6 | Is reaching the sign-in screen on by default? | **Open, in S6.** Recommended: off |
| D7 | UAC prompts: once the agent serves them, any program running as the signed-in user can approve its own elevation on an administrator's account (§3.2). What is the default? | **Off until an administrator turns it on for the machine** (owner, 2026-12-16: "yes" to the recommendation). The alternative, on by default, matches AnyDesk and gives up UAC's protection on every machine that installs ShareCtrlScreen |
| D8 | Does a **view-only** viewer see the lock screen and UAC prompts? They can show account names, notifications and a password someone reveals while typing locally. And the lock-screen curtain (a locked session shown on `Default`: wallpaper, clock, notifications the user allows there; found in U3.0)? | **Decided** (owner, 2026-12-16, as recommended): a view-only viewer does **not** see the lock screen or prompts; it gets `blocked` with the reason. It **does** see the curtain, as the normal desktop, since the host can already show it today and it shows less than the desktop |
| D9 | "Lock remote computer" | Kept from the approved outline, offered only by a host in `password` mode (design review, 2026-11-27) |
| D10 | U3.1b: build 10a §4.1's new-device fallback (a new device when the same one stays dead, and the engine rebuilding the encoder on it)? | **Not now** (owner, 2026-12-16), as recommended. Runs 5 and 6 show releasing first is enough on this PC, and the fallback is an engine change (encoder rebuild on a device change) with nothing to test it against. It stays designed in 10a §4.1; it is built if a device's W8 or U3 checklist shows the same device dead after releasing first |

## 6. Risks

| Risk | Mitigation |
|---|---|
| A program running as the signed-in user uses the agent | The agent's reach is decided on the SYSTEM side (§3.2): the lock screen only, unless an administrator enables UAC prompts. What remains (the lock screen's picture, password guesses that can lock the account out, the typed password passing through the host) is stated in the README |
| Another local account squats the pipe's name to imitate the agent or to block it | A random name published by the service after the pipe exists; the host accepts only a pipe owned by SYSTEM; the host connects without letting the server impersonate it |
| The hardware encoder cannot be created, or stops, while the Winlogon desktop has input | U3.0 answers this on a device before the rest is built |
| Windows refuses a password typed by software on the lock screen (§8 row 17) | U3.0 item 1 answers it first. A "no" stops U3 and opens the credential-provider question (§9 item 11) |
| The verified normal-desktop path regresses | The duplication code does not change behaviour (U3.1); the agent is tried only after `OpenInputDesktop` is refused; the W8 checklist is re-run in U3 |
| Keys stuck across the change between desktops (the Enter that submits the password, Win+L) | One ledger of held keys in the host, which sees every event; key-ups always pass (10a §3.8) |
| The agent or the pipe dies while the machine is locked | The wrapper falls back to today's retry loop and reports `blocked`; the service restarts the agent with the existing doubling delay |
| The installer cannot replace `sharectrl-service.exe` because an agent still runs from it | The service ends the agent and waits for it before it reports stopped; `--stop-service` also ends agents left behind by a dead service |
| A SYSTEM process parsing messages from a user process | Size limits, strict parsing, no `unsafe` in the parser, a test for every malformed shape; a parse error closes the connection and logs no payload |
| A locked machine's display is asleep and delivers no picture | The attachment does not depend on a first frame; the first forwarded input wakes the display (10a §5.4) |
| An unsigned SYSTEM process that injects into Winlogon looks like malware to antivirus | Unknown until device runs; noted in the checklists |
| A pre-login session is live when someone signs in (U6) | Constrained in §3.8, designed in S6 |
| A manual install in a folder the user can write lets the user replace the service binary | Exists today (`README.md:307`), not made worse by this plan; noted for the owner |

## 7. Design review (2026-11-27) → changes

One independent adversarial review of this plan and 10a at `469a212`. Its claims about the code
were checked against the code before being accepted; its claims about Windows behaviour could not
be checked (§8) and were accepted where the safer design costs little. Where this section and
§2–§6 or 10a disagree, this section wins.

### Blockers, fixed in the design

1. **The agent is a confused deputy for the user's own programs.** The first draft listed the
   pipe's access list and the peer checks as the mitigation. They are not one: the host is medium
   integrity (`crates/elevation/src/uiaccess.rs:10-13`), so a same-user program can copy its pipe
   handle or run code inside it. → §3.2: the threat model is written down; the agent decides by
   machine state on the SYSTEM side; the lock screen and UAC prompts are separated; UAC control is
   an administrator's machine-wide switch and an owner decision (D7).
2. **The host could not authenticate the agent, and the pipe's name could be squatted.** A
   predictable name in a machine-wide namespace lets any local account create it first; the
   server check as drafted needed the host to open a SYSTEM process. → §3.3, 10a §3.4: a random
   name published by the service; the host checks the pipe object's owner and session.
3. **The recommended sign-in handover was a cross-account takeover.** A session begun with one
   account's ShareCtrlScreen password would have continued into whichever account signed in
   locally, and a user-level process would have written the machine-wide profile. → §3.8: the
   recommendation is struck; two constraints are fixed now; the rest is S6.
4. **"Several sessions on one host" cannot happen, and several captures in one session can**
   (facts 12). The draft's protocol had one frame slot and no way to tell captures apart. →
   10a §3.4 and §5.11: attachments with ids, one per capture object; pop-outs and the monitor
   switch use them like the main picture.

### Major, folded in

5. **Pipe I/O.** Blocking reads and writes on one handle from two threads serialise each other,
   and the draft made the transport thread wait up to 3 s. → overlapped I/O, one writer thread
   per end, results delivered asynchronously, nothing on `sct-transport` waits (10a §3.8, §6).
6. **Held keys.** The draft had the agent release keys after the desktop had left its reach, and
   left unsaid who releases a key pressed on one side and released on the other. → one ledger in
   the host; key-ups always pass (10a §3.8, K9).
7. **The "create the encoder later" fallback was not a design.** → removed; U3.0 is a gate.
8. **Display asleep.** → 10a §5.4; first step of U3's checklist.
9. **State machine gaps.** A size change now reaches the engine as `Lost` (the size is re-read
   only there, `media/host.rs:813-817`); "refused" means `OpenInputDesktop` was denied, nothing
   else; the constructor still returns `NoOutput` so the primary-display fallback keeps working
   (`host.rs:308-318`); U1 has its own reason, `NotSupported` (10a §4.1).
10. **A late answer leaked a section into the host.** → attachments have ids; an answer nobody
    waits for is closed and detached; sizes are validated before mapping (10a §3.4).
11. **Job objects across sessions** may not be allowed. → unverified list; the agent also exits
    when its control pipe closes; `--stop-service` ends agents left behind (10a §3.7).
12. **The agent's DPI awareness.** The service binary has no manifest (`service/build.rs`), the
    app is Per-Monitor-V2 (`app/sharectrl.manifest:16`) and the injector's geometry depends on it
    (`crates/input/src/lib.rs:106`). → the agent sets it at start (10a §3.5).
13. **Owner decisions presented as settled.** View-only viewers and secure screens → D8. UAC
    default → D7. Lock → D9. D5 was the reviewer's to decide: shared memory.
14. **Phases.** UAC control would have shipped in U3 and been verified in U5; U2 would have
    shipped an agent that does nothing. → U3 serves the locked session only and is built on a
    feature branch; U5 adds prompts; U2 is the service fix alone and can ship first.
15. **A network-facing SYSTEM process in U6** contradicted §3.1 without discussion. → an S6
    constraint (§3.8).

### Minor, folded in

- Citations corrected: the forced keyframe is `media/host.rs:819`; `Toast` is
  `crates/engine/src/events.rs:113`; the viewer's link-trouble panel is `app/ui/tabs.js:250`
  (`session.js:153` is the host's modal); the view type is `SessionView`
  (`crates/engine/src/session/active.rs:117`); `README.md:35` does not mention the sign-in screen.
- The native Session menu is documented as "exactly three always-enabled items"
  (`app/src/menu.rs:15`); adding two conditional items changes that contract and is part of U4.
- The agent acts on an allow-list of desktops (`Winlogon`), not on "anything but `Default`".
- A file drop presses the paste chord after the transfer
  (`crates/engine/src/session/files.rs:169-170`); it is skipped unless the screen is `normal`.
- A paused stream learns of a lock when it resumes (fact 13); the invariant says so.
- `hstate` carries the kind of secure screen, so the viewer does not call a UAC prompt a lock
  screen.
- `hstate` and the result message are sent only to a viewer that advertises them, as CLAUDE.md
  requires, instead of relying on old viewers ignoring them.
- The pre-login password hash is enough to answer the challenge
  (`pans/00-OVERVIEW-AND-PROTOCOL.md:132-138`), so it is a secret and belongs in the OS secret
  store at machine scope, not in an access-controlled file or key (S6).
- Small contracts added in 10a: how the agent gets its control handles; an agent started by hand
  refuses to run; the setting toggled while attached; logs carry no payload and are not truncated
  at each start; the agent is terminated at system shutdown without the 5 s wait; no COM
  single-threaded apartment on the agent's threads.

### Not changed

- Each change of source forces a keyframe outside the one-per-second limit
  (`media/host.rs:819` against `:727`), so a UAC prompt costs two. Kept; U5's checklist watches
  the bitrate.
- Starting the host at raised integrity was suggested as a defence. Not adopted: the review
  itself notes it does not close the ways code gets loaded into the host, and §3.2 no longer
  depends on the host being trustworthy.

## 8. What Microsoft's documentation says (read 2026-11-27)

Two research passes read `learn.microsoft.com` for every Windows claim of this plan and 10a; the
deciding sentences were checked again against the saved pages before being accepted. `W` is
`https://learn.microsoft.com/en-us/windows/win32`. **Confirmed** means a fetched page says it.
**Device** means the documentation is silent and a device must show it (the U3.0 spike or the
named checklist). Builders cite these pages in their modules' `//! ## References` blocks.

| # | Claim | Result | Source | Consequence |
|---|---|---|---|---|
| 1 | The sign-in screen, the Ctrl+Alt+Del screen and UAC prompts are on the `Winlogon` desktop of `WinSta0`; user programs cannot open it | **Confirmed.** "The Winlogon desktop's security descriptor allows access to a very restricted set of accounts, including the LocalSystem account"; the system switches to it "when the user presses the CTRL+ALT+DEL key sequence, or when the User Account Control (UAC) dialog box is open". The lock screen is only called "a secure desktop" | `W/winstation/desktops`, `W/secauthn/winlogon-states` | The allow-list of `Winlogon` (10a §3.5) stands. A secure screen saver uses a third desktop, `ScreenSaver`: U3.0 item 8 |
| 2 | Desktop Duplication of the secure desktop needs LocalSystem | **Confirmed** for the account ("only an application that runs at LOCAL_SYSTEM can access the secure desktop"); a desktop switch or mode change gives `DXGI_ERROR_ACCESS_LOST`; not available in session 0. **Device** for the thread's desktop. New: "A process can have only one desktop duplication interface on a single desktop output"; `DXGI_ERROR_UNSUPPORTED` and `DXGI_ERROR_SESSION_DISCONNECTED` are retry cases | `W/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput`, `…/nf-dxgi1_2-idxgioutputduplication-acquirenextframe`, `W/direct3d11/direct3d-11-1-features` | The agent must be in the user's session (it is). One duplication per output in the agent: 10a §3.5 |
| 3 | Desktop Duplication with the display asleep | **Device.** Documented nearby: "when the console is locked, Windows waits for 60 seconds of inactivity before powering off the display" | `https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/monitor-powers-off-when-pc-locked` | Connecting to an already locked host normally meets a display that is off: 10a §5.4 is the common path. U3.0 item 3 |
| 4 | The hardware encoder works while the Winlogon desktop has input | **Device.** Nothing documented either way | — | U3.0 item 2. **Run 1–3:** a SYSTEM process attached to `Winlogon` created and ran the software encoder there; the hardware one failed on that PC for an unrelated reason (the adapter mismatch, fixed in the codec) |
| 5 | `TokenSessionId` on a duplicate of a LocalSystem token needs SeTcbPrivilege and gives a SYSTEM process in that session | **Confirmed** ("must have the Act As Part Of the Operating System privilege"; "The process is run in the session specified in the token") | `W/api/winnt/ne-winnt-token_information_class`, `W/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw` | 10a §3.7 launch stands |
| 6 | A process in a user's session can be put in a job object created in session 0 | **Confirmed with a condition:** "A job is associated with the session of the first process to be assigned to the job"; all its processes must be in that session | `W/api/jobapi2/nf-jobapi2-createjobobjectw`, `…/nf-jobapi2-assignprocesstojobobject` | A fresh job per agent launch, the agent its first process, never reused across sessions (10a §3.7). U3.0 item 7 confirms |
| 7 | A SYSTEM process can read whether a session is locked | **Partly.** `WTSINFOEX_LEVEL1.SessionFlags` has `LOCK`, `UNLOCK` and `UNKNOWN` (0xFFFFFFFF); the query fails when Remote Desktop Services is not running; on Windows 7 the two values are reversed. `LockWorkStation`'s page says the documented way to know is the session notification. Timing against the desktop switch: **Device** | `W/api/wtsapi32/ns-wtsapi32-wtsinfoex_level1_w`, `…/nf-wtsapi32-wtsquerysessioninformationw`, `W/api/winuser/nf-winuser-lockworkstation` | The service's lock and unlock events are the primary source; the query gives the value at start; unknown never counts as locked (10a §3.5). U3.0 item 5 |
| 8 | `SendSAS(FALSE)` works from a LocalSystem service and is governed by a policy whose default forbids services | **Confirmed** for both ("an application must either be running as a service or have the uiAccess attribute"; "If you disable or don't configure this setting, only Ease of Access applications running on the secure desktop can simulate the SAS"). The agent is not a service, so it cannot call it. The policy's key is `Software\Microsoft\Windows\CurrentVersion\Policies\System`; its value name and numbers are **not on Learn**. Which session a service in session 0 reaches is not documented; impersonating a token of the session is ("simulates a SAS on the session associated with the impersonated token") | `W/api/sas/nf-sas-sendsas`, `https://learn.microsoft.com/en-us/windows/client-management/mdm/policy-csp-admx-winlogon` | The call stays in the service (10a §3.6). D3's handling of the value is verified on a device in U4 |
| 9 | `OpenInputDesktop` in a disconnected session | **Confirmed, and not a refusal:** it "returns a handle to the desktop that becomes active when the user restores the connection" | `W/api/winuser/nf-winuser-openinputdesktop` | A disconnected session is never reported as `blocked` because of this call |
| 10 | `SetThreadDesktop` fails on a thread that owns windows or hooks | **Confirmed** | `W/api/winuser/nf-winuser-setthreaddesktop` | 10a §3.5 threads stand |
| 11 | A current lock screen is dismissed without Ctrl+Alt+Del unless policy says otherwise | **Partly.** Dismissal by "touch, the keyboard, or by dragging it with the mouse" is documented; two Microsoft pages disagree on the policy's default | `https://learn.microsoft.com/en-us/windows/client-management/mdm/policy-csp-admx-controlpaneldisplay`, `…/policy-csp-localpoliciessecurityoptions` | A plain click may not be enough (U3 checklist). Managed machines can require the SAS: U4 is needed |
| 12 | `RegisterServiceCtrlHandlerExW` with `SERVICE_ACCEPT_SESSIONCHANGE` delivers lock, unlock, logon, logoff and console events | **Confirmed**, with values (`SERVICE_CONTROL_SESSIONCHANGE` 0xE; `WTS_SESSION_LOGON` 0x5 … `WTS_SESSION_UNLOCK` 0x8) and rules: "a service will only be notified of a user logon if it is fully loaded before the logon attempt is made"; the handler "should avoid operations that might block, such as taking a lock"; controls are accepted only once running | `W/api/winsvc/nc-winsvc-lphandler_function_ex`, `W/termserv/wm-wtssession-change`, `W/api/winsvc/nf-winsvc-setservicestatus` | U2 as designed; the 2 s poll must stay |
| 13 | `WTSQueryUserToken` when nobody is signed in | Needs LocalSystem and SeTcbPrivilege (**confirmed**); the error is **not documented**. `WTSGetActiveConsoleSessionId` returns 0xFFFFFFFF also while the console session is being attached or detached | `W/api/wtsapi32/nf-wtsapi32-wtsqueryusertoken`, `W/api/winbase/nf-winbase-wtsgetactiveconsolesessionid` | The supervisor treats any failure as "no user yet" and never branches on one error code |
| 14 | Synchronous pipe I/O on one handle is serialised across threads | **Confirmed** ("If this flag is not specified, then I/O operations are serialized") | `W/api/fileapi/nf-fileapi-createfilew`, `W/ipc/synchronous-and-overlapped-input-and-output` | Overlapped I/O, one `OVERLAPPED` and event per pending operation |
| 15 | An unlabelled pipe is treated as medium integrity; an explicit label keeps low-integrity processes out | **Confirmed**, with a refinement: the default policy blocks writes only | `W/secauthz/mandatory-integrity-control`, `W/api/winnt/ns-winnt-system_mandatory_label_ace` | The label also blocks reads: `S:(ML;;NWNR;;;ME)` (10a §3.4) |
| 16 | A medium-integrity process cannot open a SYSTEM process or its token | **Partly.** Integrity leaves it at most `SYNCHRONIZE`, `PROCESS_QUERY_LIMITED_INFORMATION` and `PROCESS_TERMINATE`; whether the default access list grants those is not documented | `https://learn.microsoft.com/en-us/previous-versions/dotnet/articles/bb625962(v=msdn.10)` | The agent's process gets an explicit SYSTEM-only security descriptor (10a §3.7) |
| 17 | Injected input reaches the lock screen's password box | **Device**, and at risk. `SendInput`'s page does not say which desktop receives the input, and a blocked call cannot be detected ("neither GetLastError nor the return value will indicate the failure was caused by UIPI blocking"). A Microsoft Q&A answer by vendor staff (2026-11-24, not documentation; the KB it cites, KB5080542, is on a site this work could not reach) says that since the January 2026 updates authentication dialogs "only accept input from trusted local sources, such as a physical keyboard, trusted UIAccess accessibility apps, or apps running elevated", with elevation "only as a temporary mitigation", and points to credential providers as the supported way | `W/api/winuser/nf-winuser-sendinput`, `https://learn.microsoft.com/en-us/answers/questions/6079966/supported-windows-11-integration-for-remote-assist` | U3.0 item 1. If typing is refused, U3 needs another way to unlock (§9). **Run 3 (2026-12-16): typing from a SYSTEM process in the session unlocked build 26300.10251** (§4 U3.0); still a device fact that a later Windows update could change, so the U3 checklist repeats it |
| 18 | Handles reach the agent by inheritance from the service | **Contradicted.** "You cannot inherit handles across sessions. Additionally, if this parameter is TRUE, you must create the process in the same session as the caller"; anonymous pipes do not support overlapped I/O | `W/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw`, `W/ipc/anonymous-pipe-operations` | 10a §3.6 rewritten: a named control pipe served by the service |
| 19 | The host can tell the pipe's server is the agent | **Partly.** The owner can be read from the handle with `READ_CONTROL`. `GetNamedPipeServerSessionId` is documented only for a handle "created by the CreateNamedPipe function", which the host's is not | `W/api/aclapi/nf-aclapi-getsecurityinfo`, `W/api/winbase/nf-winbase-getnamedpipeserversessionid` | The owner check is the contract; the session check is added only if U3.0 item 6 shows it works |
| 20 | The pipe's access list keeps other sessions and squatters out | **Confirmed**, with two corrections: pipe names are machine-wide and Microsoft says to "use the logon SID on the DACL"; `FILE_GENERIC_WRITE` includes the right to create instances ("FILE_APPEND_DATA and FILE_CREATE_PIPE_INSTANCE have the same definition") | `W/ipc/named-pipe-security-and-access-rights`, `W/api/namedpipeapi/nf-namedpipeapi-createnamedpipew` | Logon SID and individual rights on both ends (10a §3.4) |
| 21 | An unnamed section's handle can be re-duplicated with more access by its holder | **Not documented** either way ("In some cases, the new handle can have more access rights than the original handle") | `W/api/handleapi/nf-handleapi-duplicatehandle` | Unchanged: the agent never reads a section. It is duplicated into the host read-only, with an explicit security descriptor |
| 22 | A volatile registry value under `HKLM` disappears at restart | **Partly.** Volatility belongs to a key, is "ignored for keys that already exist", and lasts until "a full shutdown"; "a fast startup shutdown is the default" | `W/api/winreg/nf-winreg-regcreatekeyexw` | A volatile key with its own security descriptor; the service clears stale names when it starts (10a §3.4) |
| 23 | The agent can make itself Per-Monitor-V2 aware without a manifest | **Confirmed**: the call must come "before you call any APIs that depend on the DPI awareness"; `ERROR_ACCESS_DENIED` means it was already set; Windows 10 1703 or later | `W/api/winuser/nf-winuser-setprocessdpiawarenesscontext` | 10a §3.5 start-up |
| 24 | The lock action reports whether the machine locked | **No.** `LockWorkStation` "executes asynchronously"; success means "the operation has been initiated" | `W/api/winuser/nf-winuser-lockworkstation` | `actr` for `lock` means "requested"; the viewer learns of the lock from `hstate` (10a §5.7) |
| 25 | After `DXGI_ERROR_ACCESS_LOST` the duplication can be made again on the same device while the lost one is still held | **No.** "In this situation, the application must release the IDXGIOutputDuplication interface and create a new IDXGIOutputDuplication"; `E_INVALIDARG` when "the calling application is already duplicating this desktop output" (read 2026-12-16) | `W/api/dxgi1_2/nf-dxgi1_2-idxgioutputduplication-acquirenextframe`, `W/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput` | U3.1b fixes `Duplicator::reinit`; the agent releases before it duplicates again (10a K22) |
| 26 | A duplication's device can be on any adapter | **No.** The device "must be created from the adapter to which the output is connected" (read 2026-12-16) | `W/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput` | Holds today: every path uses adapter 0 for both the device and the output (10a §9 item 8). The agent finds the output's adapter by its GDI name (10a §3.5); monitors on another adapter are §10 F6 |

Nothing in this plan counts as working until its device checklist passes (decision #15).

## 9. References review (2026-11-27) → changes

What §8 changed in the design. Each item is in 10a already. The parts of 10a that changed belong
to U3 and later; they are reviewed again with the rest of U3's structure after the U3.0 spike,
before U3.1 starts. U1 and U2 are not affected except where noted.

1. **The service ↔ agent channel is a named pipe served by the service** (10a §3.6). Inheriting
   two anonymous pipe handles across sessions is ruled out by the documentation (§8 row 18).
2. **`SendSAS` stays in the service** (§8 row 8); the branch "the agent may call it" is closed.
   The service aims at the agent's session by impersonating the agent's end of the control pipe
   while it calls, which is the documented way to choose the session.
3. **Lock state comes from the service's session events**, with the query as the start value and
   "unknown" never treated as locked (§8 row 7, 10a §3.5).
4. **The client pipe** (10a §3.4): the session's logon SID instead of the user's SID; individual
   access rights on both ends; a label that blocks reads as well as writes; the owner set
   explicitly; the published name in a volatile key that the service clears at start; the host's
   check rests on the owner.
5. **The agent's process and its sections get explicit security descriptors** (§8 rows 16, 21).
6. **One job object per agent launch** (§8 row 6); review item 11 of §7 is relaxed accordingly.
7. **One duplication per output in the agent** (§8 row 2). What a second attachment to the same
   output gets is open in 10a §3.5 and is settled in U3's structure review.
8. **A sleeping display is the normal case** when connecting to a locked host (§8 row 3).
9. **`lock` reports "requested"** (§8 row 24).
10. **U2:** the handler takes no lock, controls are accepted only once the service reports
    running, and the poll stays because a sign-in before the service has loaded is never
    notified (§8 rows 12, 13).
11. **U3.0 has a new first question** (§8 row 17). If Windows refuses a password typed by the
    agent, the lock screen needs a different mechanism. Microsoft's answer names a credential
    provider; that is a new design with its own plan, structure and review, and a decision for
    the owner. Nothing of U3 beyond the spike is built before this is known. U1 and U2 are
    useful either way.

For the owner's open decisions (§5), from the reading:

- **D3.** The policy exists and its default forbids services (§8 row 8). The value's name and
  numbers are not in Microsoft's documentation, so "set it for the moment of sending and put it
  back" rests on a device test in U4, not on a citation.
- **D7.** Windows has its own administrator switch for a related case: "UIAccess programs
  (including Windows Remote Assistance) can automatically disable the secure desktop for
  elevation prompts" for standard users (`EnableUIADesktopToggle`, off by default). The host is a
  UIAccess program (§2 fact 1). It does not replace D7: it does not cover administrators'
  prompts, and it removes the secure desktop instead of serving it.

## 10. Follow-ups found on the way (not part of a phase yet)

| # | What | Found | Status |
|---|---|---|---|
| F1 | **A brief "no console session" is treated as a session change.** `WTSGetActiveConsoleSessionId` returns 0xFFFFFFFF while the console session is being attached or detached (§8 row 13). `Supervisor::follow` (`service/src/supervise.rs`) resets on it, so the same session id coming back counts as new: a second host is launched while the first still runs, it steps aside with exit code 0, the policy records a clean exit, and the first host is no longer watched. If that host later crashes it is not relaunched until the session really changes. The behaviour predates U2 (the old `poll` did the same) and was kept unchanged there | U2 review, 2026-11-27 | **Fixed** in `0bb6fec` (owner, 2026-12-17: fix as recommended). A "no session" shorter than `NO_SESSION_GRACE` (6 s, three polls) keeps the session, its watched host, its user and its backoff; nothing is launched or checked meanwhile; the same session coming back carries on, another one is a change at once, one that lasts the grace is a change. Tests in `service/src/supervise.rs`. **Device-pending**: [checklists/UNLOCK-U2.md](checklists/UNLOCK-U2.md) step 4 (the log lines it names); a real "no session" moment cannot be made on purpose, so it is read from the log whenever one happens |
| F7 | **Switching back to a session whose host still runs launches a second one.** Found with F1, 2026-12-17: fast user switching from A to B and back to A is a session change each time (a different id), so back in A's session the service launches a host while A's first host still runs; the new one steps aside with exit code 0, the policy records a clean exit, and A's running host is not watched, so a later crash of it is not relaunched until the session changes again. U2's checklist (step 4) describes the step-aside as expected. The same symptom as F1, by another path | F1, 2026-12-17 | **Open: the owner decides.** Recommended, as its own small task: remember the host per session (its process handle and state) instead of only for the active one, so returning to a session finds its host still watched and launches nothing |
| F2 | **`full_session_over_real_webrtc` could fail on the untouched tree** ("surface hidden after the session", `crates/engine/tests/loopback.rs`): the test asserted the surface was hidden the moment both roles were idle, but the hide is queued after that and applied asynchronously. About one suite run in ten on `5e8ac67` in a loaded container | U1 build, 2026-11-27 | **Fixed** in the test (`d4ac638`): it waits for the hide. The engine's order is as designed (U1 review) |
| F3 | **The viewer cannot tell which video belongs to after a block.** `hstate` and video travel separately, so the viewer does not know which frame is the host's first after a block. U1 uses "the next keyframe", which leaves two rare cases (10a K21): a keyframe from before the block that arrives late is shown, and a restart keyframe that arrives before `normal` is lost, after which a still screen stays black until the host has a new frame to encode (the host answers a keyframe request only with a captured frame, `crates/engine/src/media/host.rs`) | U1 CI and review, 2026-11-27 | **Fixed** in `b9dded1` (owner, 2026-12-17: fix as recommended). Every `hstate` carries `from`, the transport's video mark (`Transport::video_mark`): frames sent before it have earlier RTP timestamps, frames after it this one or a later one, on every stream. An older viewer ignores the field and an older host sends none (the viewer then keeps U1's "next keyframe" rule), so no capability flag of its own: `hstate` is already sent only to a viewer with `Caps::hstate`. At a block's end the viewer skips every frame before the mark, keyframes included, and keeps a picture decoded while blocked when its keyframe is at or after the mark; both comparisons hold for 60 s only (`MARK_WINDOW`), far inside the 6.6 h in which 32-bit RTP time compares the right way, so a lock left overnight cannot flip them. On a still screen the host answers a keyframe request by encoding its last frame again (`VideoEncoder::encode_again`; Media Foundation, OpenH264 and the mock keep it; VideoToolbox, VA-API and NVENC, on platforms that never report `blocked`, keep the default and wait for the next change as before), never after a capture loss or on a new encoder. The second part also fixes a pop-out window opened on a still monitor, which stayed black before. Tests: `crates/protocol` (wire, wrap), `crates/transport` (`VideoClock`), the mock and OpenH264 encode-again tests, the Media Foundation shape test (CI, Windows), and in `crates/engine/tests/loopback.rs` `video_from_before_the_lock_that_arrives_after_it_is_not_shown` (now with a late keyframe), `the_hosts_first_frame_after_a_lock_is_shown_when_it_arrives_first` and `a_still_monitor_in_a_popout_window_shows_its_picture`, each failing without its part. CI green on Windows, macOS and Linux at `28b4d93`; there the OpenH264 round trip ran on all three, and the Media Foundation shape test passed, though its log does not show whether the runner had a Media Foundation encoder or the test skipped. The two loopback tests that need `--features test-hooks` (the first two above) ran in the build container only: CI's `cargo test --workspace` does not enable that feature, which also leaves U1's own test-hooks tests out of CI. **Device-pending**: [checklists/UNLOCK-U1.md](checklists/UNLOCK-U1.md) §1 step 6 and §7 step 3 |
| F4 | **The decoder picks the first hardware MFT whatever its adapter.** `enumerate_decoder` (`crates/codec/src/decode.rs:585`) activates the first `MFTEnumEx` result, as the encoder did before `e0f9274`, and does not try the others or fall back to software when that one fails to configure. On a multi-GPU viewer a vendor decoder of the other GPU could be chosen. Not reported broken: on NVIDIA no hardware decoder MFT enumerates and Microsoft's decoder is used (checklists/I5.md) | Encoder fix, 2026-12-16 | **Fixed** in `17f41e7` (owner, 2026-12-17: fix as recommended). `Decoder::new` tries the hardware decoders of the video surface device's own adapter, each built end to end, then every hardware decoder, then the software one; abandoned candidates and the decoder on drop are shut down; the listing is shared with the encoder (`crates/codec/src/mft.rs`). What the viewer advertises is unchanged: a viewer whose only hardware AV1/HEVC decoder is on another GPU still advertises that codec, and its decoder then falls back to software. **Device-pending**: on a multi-GPU PC used as the viewer, `app.log` names the decoders "for the video surface's adapter" and the one in use; CI's golden decode test (`media_foundation_decodes_the_golden_streams`) runs the new path on Windows |
| F5 | **A monitor switch to a monitor a pop-out shows opens a second capture of that output before closing the pop-out.** Before the fix, the new main capture was created at `crates/engine/src/media/host.rs:706` and the pop-out closed only at `:747`. Windows allows a process one duplication of an output, so on the normal desktop the new capture fails and the switch is refused ("Could not switch monitors"; the mock with Windows' rule shows it); on the lock screen the agent refuses the second attachment (`TooMany`, 10a §3.4) | 10a review, 2026-12-16 (item 6) | **Fixed** in `5ac7f89` (owner: fix, 2026-12-16): the switch closes the pop-out, waits up to 2 s for its capture to end, then opens its own; no pop-out of the target can start meanwhile (`crates/engine/src/media/host.rs`, `HostStreams::take_showing`). The mock now has Windows' one-capture-per-output rule (`MockPlatform::exclusive_outputs`), and `switching_to_a_popped_out_monitor_closes_the_popout_first` (`crates/engine/tests/loopback.rs`) fails without the fix. Device-pending: a monitor switch to a popped-out monitor on a Windows host with two monitors |
| F6 | **Monitors on a second GPU are never listed or captured.** `displays.rs` enumerates only `EnumAdapters1(0)`'s outputs and capture always duplicates on adapter 0, so on a PC whose monitors hang off two adapters, those of the second are missing from the monitor list | 10a review, 2026-12-16 (item 8) | **Later, as its own feature** (owner, 2026-12-16): listing per adapter, a device per adapter, the encoder on that device. Not part of plan 10 |
