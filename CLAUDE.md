# agent-desk: working on the code

What it does and how to use it is in [README.md](README.md) and
[docs/browser.md](docs/browser.md). This file holds how it is built, the rules a change
must keep, and the reasons that aren't visible in the code. Update whichever file covers
what you change; a new command also goes in `src/cli.rs` (or `src/browser/table.rs`) and the
README table.

## Build and test

```sh
cargo build --release --locked
cargo test --release --locked     # Rust unit tests
python3 tests/cli.py              # the command line, on sessions of its own
python3 tests/pages.py            # browser verbs on a local test site, Firefox and Chromium
python3 tests/obsidian.py         # the private Obsidian, on a vault made for the test
python3 tests/sessions.py         # several sessions, on a runtime base of its own
python3 tests/pane.py             # the pane, inside a desktop of its own
```

- `sessions.py` tests this checkout's release build (`AGENT_DESK_BIN` overrides) and never
  touches running desktops. `--browser` adds a Firefox per session and the browser verbs;
  `--reach PATH` uses another Reach.
- `smoke.py` drives a real GTK app in an **already running** desktop: input, Unicode, chords,
  pointer, geometry, hidden desktops, screenshots, handoff, accessibility. It refuses a paused
  session and saves evidence under `/tmp/agent-desk-smoke-*`. Park the pointer first, since one
  left over the app window adds a motion event that fails the scale check:

  ```sh
  agent-desk start && agent-desk move 0 0
  AGENT_DESK_BIN=target/release/agent-desk /usr/bin/python3 tests/smoke.py
  ```

- Test the pane inside a second, disposable session, never as a window on the host.
  `AGENT_DESK_PANE_DEBUG=1` prints its input events to stderr.
- Try a build beside the installed one with `AGENT_DESK_RUNTIME=$XDG_RUNTIME_DIR/agent-desk-test`.
  A running supervisor keeps its old binary until its session restarts.

## Layout

| Path | Holds |
| --- | --- |
| `src/main.rs` | Dispatch: which command runs in the client and which goes to the supervisor |
| `src/cli.rs` | The command table. Parsing, `--help`, zsh completions and "did you mean" come from it, so a new command starts here |
| `src/sessions.rs` | `-s` and running a command in several sessions, `start`, `stop`, `sessions`, `remove` |
| `src/steps.rs`, `src/waits.rs` | Commands made of several requests (`do`, `look`, `click`, `diff`, `ask`); `wait` and `watch` |
| `src/doctor.rs` | `doctor` |
| `src/desktop/` | The supervisor: `mod.rs` state and `handle()`, `boot.rs` startup, `serve.rs` the loop, `procs.rs`/`apps.rs` launched apps, `history.rs`, `claim.rs`, `input.rs`, `clipboard.rs`, `capture.rs`, `windows.rs`, `native.rs`, `obsidian.rs` |
| `src/watch.rs` | State pushed to `watch` clients |
| `src/look.rs`, `src/vision.rs` | `look`; wait-idle, compare, diff, OCR |
| `src/keys.rs`, `src/x11.rs` | Key names, chords, the input-only RFB client; is the focused window X11 |
| `src/throwaway.rs` | `run --throwaway` / `--offline` and `changes` |
| `src/util.rs` | Paths, session names, control-socket client, process identity |
| `src/browser/` | The browser verbs: `table.rs` the list, `engine.rs` Marionette and chromedriver, `lifecycle.rs` start, stop and state, `page.rs`, `forms.rs`, `audit.rs` the verbs, `js/` what runs in the page |
| `src/a11y/`, `src/dbus.rs` | `controls`, `press`, `fill`, `a11y` over AT-SPI: `desk.rs` reads the bus, `control.rs` names and risks, `session.rs` the commands; a small blocking D-Bus client |
| `src/words.rs` | Quoting, cutting, and which names count as risky; shared by the two above |
| `src/pane/` | The viewer: `mod.rs` the window, `session.rs` one session as a tab knows it, `input.rs` your mouse and keys, `commands.rs` toolbar and runner, `tabs.rs`, `view.rs`, `compare.rs`, `panels.rs` history and logs, `rfb.rs` view client, `apps.rs`/`icons.rs` Apps menu, `theme.rs`/`style.css` |
| `src/session.zon` | The Reach config every session runs |
| `scripts/build-wayvnc.py`, `scripts/build-river.sh` | The private WayVNC and river |
| `patches/river/` | The fix the private river has |

A command goes: CLI → JSON line on the session's `control.sock` → `Desktop::handle()` →
Reach's agent socket (windows), WayVNC's `input.vnc` or `wtype` (input), or grim (screenshots).

## Rules a change must keep

- **Never touch the host desktop.** `HOST_ENDPOINTS` are stripped from the environment
  (`SSH_AUTH_SOCK` too: an app here must not sign with the user's keys unasked, though git over ssh
  in a desktop terminal then needs it passed on), private D-Bus activation is updated only inside
  the new bus, and there is no host-input fallback and no uinput. A missing endpoint is an error.
- **Unix sockets only** for WayVNC and control, in 0700 directories; WayVNC has no
  authentication of its own. The browser's automation ports are the only TCP, on 127.0.0.1.
- **Gate every command that acts.** A new one belongs in `MUTATIONS` (claim and pause checks).
  `USER_COMMANDS` may skip the gates when the request says `"user": true`
  (`AGENT_DESK_AS_USER=1`: the pane's runner, a bar). View, pause, resume and stop are never gated.
  All of this is advisory between same-UID processes, not a security boundary.
- **Never log typed text, field values, script source or query strings** in `activity.jsonl`. A key
  that writes a character is typed text (`history::keys`), and an error can quote any of them
  (`error_of`).
- **Commands are serialized.** Nothing slow may run in the supervisor that could run in the client.
  It waits for no client either: half a request, an unread reply and a `kill` that isn't obeyed are
  entries in the loop's lists (`serve.rs`).
- **Nothing in the supervisor may end it but river's end and `stop`.** A failed write, a panic in
  one command or a client's mistake costs that command. Log with `say`: `eprintln!` panics on a full
  disk.
- **Everything of a session has `XDG_RUNTIME_DIR=ROOT/session`** in its environment. `end_strays`
  finds by it what left its process group or outlived a killed supervisor; `stop`, `start` and
  `remove` all call it.
- **Delete session folders with `remove_tree`.** It refuses where something is mounted: a document
  portal's mount shows the user's real files, and deleting them there deletes them.
- **Identify processes by pid and starttime**, never by name; pids get reused.
- **Requests stay compatible** with supervisors from before an update: they keep running.
  See the fallbacks for `watch` (`watch::pushes`) and multi-token claims (`request_within`).
- **Run our own commands through `util::exe()`**, asked each time, never a path kept from the start. grabbit
  installs each version in a folder of its own and deletes the last one, under an open pane too.

## Runtime directory

`$XDG_RUNTIME_DIR/agent-desk` is `main` and the base; others are `sessions/NAME` below it.

| File | Purpose |
| --- | --- |
| `control.sock` | Requests, one JSON line each way |
| `status.json` | Whole state, rewritten on change. A killed supervisor leaves it behind: check `supervisor.json` (pid, starttime) |
| `environment.json` | The session's environment for apps |
| `input.vnc`, `view.vnc` (`.ctl`) | WayVNC servers for agent input and for viewers |
| `session/` | The private `XDG_RUNTIME_DIR`: Wayland socket, `reach.sock` (state), `agent.sock` (commands) |
| `activity.jsonl` | History, one line per request |
| `supervisor.log`, `river.log`, `input.log`, `view.log`, `app-PID.log` | Logs, fresh on every `start` |
| `error.json` | Why startup failed |
| `lifecycle.lock` | Held by `start`, `remove` and the end of `stop` |
| base only: `pane.lock`, `pane.show`, `pane.json` | One pane at a time; the tab it is asked to show (read once, then deleted); the tab it has open |

- `status.json` and `pane.json` are read by the host's quickshell bar
  (`~/.config/quickshell/AgentDesktopState.qml`), which also writes `pane.show`. Its window
  previews read `environment.json` too. Changing these files or their fields breaks it.
- Nothing an app opens may start the person's own apps (`src/desktop/opening.rs`). Apps get
  `~/.local/state/agent-desk/bin` first in `PATH`, holding an `xdg-open` that only logs.
  It lives in state because `/run/user` is mounted noexec; `start` refuses if apps would resolve
  another. An unshimmed `xdg-open` once started a second Zen on the real profile. GTK apps never run
  it, and grabbit environments replace `PATH` and `XDG_DATA_DIRS`: a file opened in Nemo started
  Obsidian on the real vault. So `XDG_CURRENT_DESKTOP` is `agent-desk:river`, for which
  `~/.config/agent-desk-mimeapps.list` makes a logger the default app for every type.
- `run` starts the user's own apps on purpose (they asked for no limits but keys and passwords). It
  stops only where their profile is open outside the session (`open_elsewhere`, by the lock's pid).
  What prints text that an agent reads goes through `words::hide_keys`; a new command that does, too.
- The supervisor runs in `$HOME` and `run` starts apps in the caller's directory. Both used to be
  wherever `start` ran; once that was deleted, bwrap-wrapped apps died with "Can't chdir".

## State is pushed

The supervisor sleeps until Reach's state socket reports a change or a pidfd says an app
exited, then sends each `watch` client one whole state. A client that connects late or reads
slowly has nothing to replay. The pane and every `wait` use this. What nothing announces (a
move or resize, a lapsed claim) is picked up within a second.

## History

`who` is `agent` (with `by` = claim name), `you` (pause, resume, view, runner requests, the
pane's `note` requests) or `system`. Reads and bare `move` aren't logged, a `move` is folded into
the next click, `shot` logs once per 10 s because OCR and wait-idle poll it, and a refused request
carries its error. Attribution follows the command, not the caller: an agent that runs `resume`
shows as "you".

## Input

- WayVNC drops the first move of a fresh desktop when it goes to 0 0, where it thinks the pointer
  is. So `Rfb::pointer` comes to its last position from the pixel beside it. The stock 0.10.1 drops
  every move to 0 0 (it keeps the last position, a fraction, as an integer); the private one
  doesn't.
- Text that a US keyboard has goes as real keys over RFB, a millisecond apart (3 ms for X11
  windows). Any other text goes through `wtype`, since WayVNC drops keysyms outside its US keymap,
  and on its standard input, since `/proc` shows arguments to every user. X11 windows get no such
  text: Xwayland reads `wtype`'s made-up keycodes in the layout it started with, and they arrive as
  digits.
- `key` sends the shifted keysym for Shift chords (`Shift+q` → `Q`, `Shift+Tab` →
  `ISO_Left_Tab`). WayVNC's `send_key_with_level` otherwise rewrites the modifiers to the keysym's
  own level, so `Super+Shift+q` arrived as a bare `q`.
- Literal typing reserves wtype's first generated keycode with an unheld Escape release; without
  it an Electron editor lost leading spaces.
- In the pane, a key's release sends the keysym its press sent. egui reports a key it can't name by
  its physical key and still sends its text, so a special key followed by text in the same frame is
  dropped (wtype's `!` arrived as Tab).

## Pane

- One writable WayVNC serves all viewers. Take over used to restart it read-write, which dropped
  every viewer; now `view --control` only sets `manual`, and the pane sends input only while the
  supervisor says manual. The input server was already an unauthenticated writable socket in the
  same 0700 directory, so this adds no exposure.
- `view` starts the pane with `setsid -f`, so stopping a desktop doesn't close it.
- Hidden tabs ask WayVNC for no frames.
- On an empty desktop Reach leaves the focus where it was, so a hidden pane still gets keys and
  draws no frame to see them in. It lets go of what is held and drops them.
- WayVNC outlives a supervisor that was killed. The pane hangs up whenever `supervisor.json`
  changes, or it would go on showing and driving the old desktop.
- A plain `pane` launch with one already open asks for no tab when the session is `main`, so
  the app launcher doesn't pull you off the tab you are on.

## Accessibility

- AT-SPI is asked level by level in batches of 100 calls; one round trip per object took seconds in
  a big window. `call_all` gives up when nothing at all arrives for a second, and a connection
  after 25 s: an app that answers a little at a time would otherwise hold up a pause.
- Ask an object only for interfaces it has: GTK logs a critical warning otherwise, and under
  `G_DEBUG=fatal-criticals` that ends the app.
- What changes something goes over the app's own socket (`GetApplicationBusAddress`). A GTK app
  whose handler opens a dialog is deaf to the connection the call came on until the dialog closes;
  on the bus that is everybody's, and the dialog could not be seen or answered.
- GTK answers `DoAction` before it handles it, so "click" means sent. The report after a press
  polls for up to 0.6 s.
- `controls.json` holds what each number stands for. Numbers only grow.
- Which names may lose data is `Control::may_lose`: the words in `words.rs` and `LOSES`, and in a
  dialog that warns (`Window::warns`: `WARNS`, or a question about saving) every button whose first
  word isn't in `SAFE`, or `SAVES` when saving is what it asks. An error with only an OK asks
  nothing. Opening a menu and filling a field are never risky.
- Nothing behind a modal window may be pressed or filled, by name or number: a person couldn't
  either. libadwaita and Qt Quick draw a dialog inside its window; it counts as one of its own.
- An exact name wins, then one that differs in case or punctuation, then whole words in the window
  in front. Half a word only gets a hint: `press Out` once pressed "Output".
- Chromium and Electron never call their window active, so where an app has no active window, the
  one Reach says has the focus is in front (`Desk::focus`).
- `Control::minor` marks what repeats the control it is in or around, or can do nothing. Only
  `--all` lists it, and a name means it only when nothing else has that name.
- Selecting gives the focus too, as a click does. Without it, LibreOffice marked C2 and typed into
  A1, and `End` after pressing a row moved the tabs.
- A table with over 500 cells is read from the one at its top left (`in_view`): a sheet's first
  500 are all in row 1. LibreOffice ignores `SetTextContents` on a cell, makes its cells anew all
  the time, and calls them enabled but never sensitive.
- A press reports once two looks agree, or after 0.6 s: a dialog closes in several steps.
- GTK 4 shows its controls only with `GTK_A11Y=atspi`. Nemo's icons claim no state at all, so one
  without any counts as shown and enabled. LibreOffice has a second, empty menu bar of height 0.
- A GTK 3 drop-down takes `Selection.SelectChild` and then calls itself by its choice, so its label
  is its name. GTK 4 check boxes have no action and refuse the focus: only a click works. A choice
  in an open GTK 4 list is pressed, then `key Return` takes it. Qt capitalises its actions, and its
  drop-downs take only the focus. A GTK 4 menu item's name is only in the text of the label it is
  labelled by. Gentoo's `dev-qt/qtbase` needs USE `accessibility` for Qt apps to list anything.

## Session's Reach config

`src/session.zon` is built in, and of the host's config only `colors.zon` is read (the border's
colours). Host binds used to come along: `Alt+Left` never reached a browser, `Super+t` opened Zen on the real profile, and an edit
between two `start`s made `diff` compare different setups.

- `--real-config` copies `~/.config/reach/*.zon` without `monitors.zon`, the brightness and reload
  binds and kitty's `--single-instance`; binds that call the shell do nothing. Both variants get
  `zz-agent-desk.zon`, merged last: a private `.env`, no autostart, gamma or shake-to-find.
- Reach finds its config through a private `XDG_CONFIG_HOME`, which `_init` sets for it alone.
  Everything else has the host's: GTK reads dark mode from `$XDG_CONFIG_HOME/dconf/user`, fontconfig
  and most apps read theirs there, and a portal looks there for what opens a link (it found Zen
  while it had Reach's). What an app saves through dconf goes to the session's own directory
  (`own_services`), or `gsettings set` would restyle the host.
- Keyring and wallet services fail on the private bus, whether one is installed or not
  (`own_services`). gnome-keyring, installed while sessions ran, was a second daemon on the user's
  real keyring files, and its unlock prompt took what `type` sent to Chromium.

## Browser

`src/browser/` runs in the CLI process and talks to Firefox over Marionette and to Chromium through
chromedriver; the supervisor's `browser` command is only the claim and pause gate. Each verb opens
a session and deletes it. `table.rs` is the one list of verbs: parsing, `--help` and completions
come from it, and a test wants a history line for each. What runs in the page is JavaScript, in
`js/`; the `script!` macro puts the shared helpers in front. Facts that cost time:

- Marionette takes **flat** capabilities. The W3C form `{capabilities: {alwaysMatch: …}}` is
  accepted and ignored, so every page alert was dismissed before `dialog` could see it.
- Set `Marionette:SetContext content` each session: one left in chrome scope failed every command
  with "privileged scope".
- A killed Firefox loses cookies it hasn't flushed. `stop` uses `Marionette:Quit`, or closes the
  windows of one without Marionette, and kills only after 15 s.
- `--signed-in` (`signed_in.rs`) copies by a list of what to take, so a new Firefox file with secrets
  stays behind. It needs `storage.sqlite` beside `storage/`, or Firefox migrates the folder.
- `signin` runs without Marionette because `navigator.webdriver` is true under it.
- Port 2899 by default, because other workers here use Marionette's 2828+N on the same desktop.
- Control numbers are a `data-agent-ref` attribute plus a counter in `browser-state-PORT.json` that
  only grows. Pages clone stamped elements, and a killed command never saves the counter, so a
  listing restamps duplicates and starts above the highest number on the page. The state file also
  has what each number was printed as, so a list that reuses its rows gets a refusal, not a press on
  another row. It isn't kept by tab: Marionette gives tabs new names in every session. Frames are
  stamped too (`data-agent-frame`), because an index shifts when the page inserts one.
- A verb holds `port-N.lock` in the session's directory from its connection to its end: two verbs at
  once shared Chromium's one session and wrote the same state file. `download` also locks the
  downloads folder, which all sessions share.
- The gate is asked once, by `browser`. Whatever acts goes through `act()`, which asks `status`
  again before each input: it leaves no line in the history, and a pause stops a long `fill`
  halfway.
- Page text goes out through `quote()` or `shown()`, and a role, console kind or request method only
  as one of our own words: a raw `role` attribute with a newline could forge a "navigated →" line.
  The page can also write the recorder's `sessionStorage` entries.
- Marionette's `NewSession` waits for a page that is loading, and hangs under Firefox's own sign-in
  prompt. Only `key Escape` gets out.
- `hook.js` keeps its own `JSON` and gives the arrays it stores `toJSON = undefined`, and what
  scripts return are arrays of their own: Prototype.js gives every array a `toJSON`. It also
  replaces `print()`, since Chromium's print dialog stops the page until it is closed, and wraps
  `attachShadow` to reach closed roots.
- Secret fields are found by type, autocomplete and name or label words, camelCase split:
  `userPassword` counts, "Passenger" doesn't. WebDriver key codes (U+E000-U+F8FF) inside text are
  refused, since `ElementSendKeys` would send them as Ctrl+V or Enter. Enter counts as pressing a
  form's submit button.
- `upload` goes through `ElementSendKeys`; the native dialog can't be driven. Symlinks are resolved
  before the path check, and a newline in a path is refused because Marionette would split it.
- Marionette's pointer never starts an HTML5 drag, so a `draggable=true` source gets synthesized
  events.
- The console and net hook runs in the page's global and writes to `sessionStorage`, so it outlives
  the Marionette session and a reload. The buffer spans the site; entries carry their page. An
  extension in `PROFILE/agent-desk-recorder` installs it at `document_start`; Firefox forgets a
  temporary add-on, so `start` opens about:blank, installs it and only then goes to the URL.
- Chromium: never send `Browser.setDownloadBehavior allow`. It saves over a file of the same name,
  so `download` saw no new file. The profile's preferences set the folder instead.
- Each verb's history line is built from the command line's names alone; the supervisor strips
  control characters and caps it at 100.
- `links --check` uses `fetch` inside the page (its cookies apply), HEAD then GET. The first HEAD
  goes without cookies, because a 401 to a request with them opens a sign-in prompt. A HEAD that
  finds nothing stays dead when GET is sent elsewhere, and links that say sign out or delete aren't
  asked for.
- `viewport` floats the window through Reach's `geometry` and measures `innerWidth/Height`, because
  `outerWidth` includes the client-side shadow. A `userChrome.css`, written only when the profile
  has none, drops Firefox's 500 px minimum. `user.js` is replaced only when its first line says it
  is ours. A window that begins to float takes a size of its own first, so a size that doesn't fit
  is sent again. Chromium has no way below 500 px but `Emulation.setDeviceMetricsOverride`, on one
  tab. No pixel-density or touch emulation: that needs `MOZ_REMOTE_ALLOW_SYSTEM_ACCESS`, which lets
  any local process on the port run code as the user.
- Chromium: one chromedriver stays attached for the browser's lifetime, so a dialog opened between
  two commands is visible to the next. Extension ids are computed from the path, as Chromium does.
  chromedriver hides `chrome-extension://` tabs.

## Obsidian

The per-device config override (localStorage `<vaultId>-config` = `.obsidian-agent`) must exist
**before** the vault first opens in the profile, or Obsidian uses and rewrites the real `.obsidian`.

- All of this happens in the launched process (`agent-desk _obsidian`, `obsidian::prepare`), which
  then execs Obsidian and so keeps its pid. In the supervisor it held up every request, a pause
  included, for seconds. Until the exec, `preparing(pid)` refuses other launches and CLI requests: a
  scratch Obsidian that is handed the vault would open it without the override.
- The first launch opens a scratch vault (`~/.local/state/agent-desk/vault`), sets the override and
  plugin trust (`enable-plugin-<vaultId>`), quits cleanly (a killed renderer loses unflushed
  localStorage) and reads both back in a second process. Every later launch re-reads them there
  first (about 1 s); a mismatch rewrites and re-verifies them, or refuses.
- Before a launch with no private Obsidian running, the real `.obsidian` is copied without
  `workspace*.json` or sync conflicts, with symlinked plugins as files. `plugin-build.json` records
  the plugin's source, version, vault and hashes.
- The client talks to the CLI socket itself, once the supervisor has allowed it and said where
  (`ask_allowed`). In the supervisor a slow plugin held up a pause for 15 s.
- The CLI is given the vault's id (`vault=ID`; a path is not accepted). By its working directory
  Obsidian takes the first vault that holds it, which for a vault above the scratch one was the real
  one, without the override.
- Only a process the `obsidian` command started is the private one (`Proc::obsidian`). By name, an
  Obsidian from `run` made the next launch skip the preparation.
- The CLI socket must belong to a live Obsidian process group this supervisor started. Electron
  rewrites its environment and title memory, so `/proc/PID/environ` can't identify it.
- Electron registered no AT-SPI app here, even with renderer accessibility on. Assert through the
  CLI, and use real input for the interaction under test:

  ```sh
  agent-desk obsidian-cli eval 'code=JSON.stringify({vault:app.vault.adapter.basePath,configDir:app.vault.configDir,file:app.workspace.getActiveFile()?.path})'
  ```

## Reach and WayVNC

- Sessions use `/usr/bin/reach` (`gui-wm/reach-9999`). The agent socket is `src/agent.zig` in
  `~/Projects/reach`, opt-in through `REACH_AGENT_SOCKET`; the host's Reach doesn't enable it, and
  its `reach.sock` is read-only. The live ebuild builds upstream, not the working tree, so try a
  local build with `agent-desk start --reach PATH`:

  ```sh
  cd ~/Projects/reach
  zig build --system zig-pkg -Doptimize=ReleaseSafe
  zig build test --system zig-pkg --summary all
  ```

- `send` and `shot --desktop` need a Reach from 2026-12-23 or later.
- river 0.4.8 panicked on WayVNC 0.10.1's separate cursor-capture session: `Server.zig` assumed
  every capture source is an output or a window. The private WayVNC skips that session when
  `WAYVNC_NO_CURSOR_CAPTURE` is set, and `-r` draws the cursor into the output instead. river
  0.5.2's source ignores cursor sessions, so the patch may no longer be needed; that is untested,
  and `start` still requires the patched binary.
- river 0.5.2 (and `main` on 2026-12-24) panics when a focused window is destroyed before it was
  mapped: only `Window.unmap()` clears the focus. `patches/river/` has the fix and a reproducer,
  and `sessions::river` picks the river built with it while it is the installed version. Without it,
  6 of 24 quick restarts of Chromium ended the session: two animation frames in the page say nothing
  of what river has shown.
  Reach's `mapped` means "has dimensions", which river also sends when an app is slow to draw, so it
  doesn't tell. The scratch Obsidian therefore has no window (`--ozone-platform=headless`): on a
  busy machine it closed undrawn 9 times out of 9.
- `wf-recorder` takes a frame only when the screen changes, and sees a request to end only at the
  next one: on a still screen it never ended and the file wouldn't play. `end_recording` moves the
  pointer a pixel aside and back, 50 ms apart so that both are drawn. Recording without that
  (`--no-damage`) took two to three cores.
- `build-wayvnc.py` records source and binary hashes and the license beside the binary. Another
  WayVNC version needs its patch reviewed; the script stops if the source doesn't match.
