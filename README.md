# agent-desk

A real headless river/Reach desktop for GUI work by agents while the normal
desktop stays usable, and `agent-desk pane`, the window that shows it. One Rust
binary: the CLI, the supervisor daemon and the pane. Two Python helpers are
embedded in it and written to the runtime dir on use: `helpers/browser.py`
(Firefox over Marionette, or Chromium through chromedriver) and `helpers/a11y.py` (AT-SPI through gi).

```sh
agent-desk start
agent-desk obsidian --plugin-dir ~/code/my-plugin
agent-desk windows
agent-desk shot /tmp/agent.png
agent-desk pane            # or: agent-desk view
```

`view` opens the pane. `view --control` pauses agent commands and gives the
pane mouse/keyboard input. `resume` revokes it; closing the pane alone leaves
the agent paused. `stop` closes the private desktop and its owned apps. No
viewer is opened automatically by startup or unattended tests.

## Sessions

Each session is a desktop of its own: river/Reach, screen, input, clipboard,
D-Bus, claim, history, browser. Everything without a name is `main`, as before
there were others. An idle one costs about 100 MB and starts in 0.3 s.

```sh
agent-desk -s fix-42 start                 # any command takes -s NAME (or $AGENT_DESK_SESSION)
agent-desk -s fix-42 browser open localhost:3000
agent-desk sessions [--json]               # what runs, who has it
agent-desk -s old,new run -- ./app --demo  # one command in each at once, output prefixed "old| "
agent-desk -s all shot /tmp/{}.png         # {} becomes the session's name; all = every running one
agent-desk diff old new --diff /tmp/d.png  # exit 1 when they differ
agent-desk -s fix-42 stop; agent-desk -s fix-42 remove   # remove drops its logs
```

- `-s` comes before the command. It outranks `AGENT_DESK_SESSION`, which outranks
  `AGENT_DESK_RUNTIME`; inside a session, apps get that session's
  `AGENT_DESK_RUNTIME`, so a plain `agent-desk` there means its own desktop.
- Named sessions live in `$XDG_RUNTIME_DIR/agent-desk/sessions/NAME`. Browser and
  Obsidian profiles are per session (`~/.local/state/agent-desk/sessions/NAME`),
  so a new name starts signed out; `remove` keeps them. The browser port is
  `main`'s 2899 or a free one. Obsidian's config folder in the vault is
  `.obsidian-agent-NAME`: ignore `/.obsidian-agent*` if the vault syncs.
- Files are still shared: two sessions editing one file race like any two programs.
- `-s a,b claim NAME` prints one `AGENT_DESK_CLAIM` that holds both tokens.
- `diff A B` compares pixels and window lists (app, title, geometry, desktop).
  Its tolerance is 0, unlike `compare`'s 0.002: one machine renders both, and a
  whole extra line of terminal text is under 0.1% of the screen. `--mask X Y W H`
  (repeatable) blanks a clock, `--timeout S` waits for the slower side, `--text`
  also compares OCR text.
- The supervisor runs in `$HOME` and `run` starts apps in the caller's directory
  (`$HOME` if it is gone). Both used to be wherever `start` ran; once that folder
  was deleted, bwrap-wrapped apps died with "Can't chdir". Relative `shot` and
  `record` paths are the caller's too.

**Sessions or desktops?** A session has one keyboard focus, one pointer and one
visible desktop, so desktops inside it don't let two things run at once: use a
session per task, agent or variant. Desktops keep one task's windows full size
(app on 1, browser on 2, logs on 3) with nothing covering what is under test.
`send ID N` moves a window there and `shot --desktop N` looks at it without
leaving the current one. Both want a Reach whose agent socket has `send` and
reports `desktop`; without it `send` says so.

## Install

```sh
cargo build --release && install -m755 target/release/agent-desk ~/.local/bin/
install -m644 agent-desk.desktop ~/.local/share/applications/
```

With grabbit (builds `main`; `grabbit update agent-desk` after a push):

```yaml
github:
  agent-desk: { src: zarnuq/agent-desk, ref: main, build: "cargo build --release --locked && cp target/release/agent-desk $OUT/" }
```

Runtime needs: river, an agent-capable Reach (`REACH_AGENT_SOCKET`, below), the
WayVNC compatibility build (below), grim, wtype, wlr-randr, dbus-run-session,
gdbus, wl-clipboard; optional: tesseract (OCR), wf-recorder, Firefox, Obsidian,
`/usr/bin/python3` with gi/Atspi (a11y). Building links libxkbcommon.

## Pane (`agent-desk pane`)

A persistent window (app id `agent-desk-pane`, one for all sessions through the
base runtime dir's `pane.lock`; a second launch exits at once). A tab per
session (**Ctrl+Alt+1..9**, **+** starts one, × removes a stopped one; its square
is green while the agent works, mauve while you drive, peach when stopped), and
three views: **Single**; **Grid**, every running session live; **Compare**, two side
by side with differing pixels marked and counted. There **Drive both** makes Take
over apply to both and sends each your mouse and keyboard. `-s NAME view` raises
that session's tab, unless you are driving another. Hidden tabs ask WayVNC for
no frames. The open tab's name is kept in `pane.json` (`{"session": "s2"}`) in the
base runtime dir, also after the pane closes, so a host bar can show that session. The window row groups windows by desktop: a number shows that
desktop, a right click on a window sends it to another.

Per session: the live desktop over its own RFB
client on `view.vnc`, a status line (idle / working / stopped / you have
control), Take over / Hand back (also **Ctrl+Alt+Space**, caught before the
view forwards keys, so it works while you type into the desktop and never
reaches it), Stop / Resume agent, an on/off switch
(`start`/`stop`), a **History** panel and a **Logs** panel (tail of any `*.log`
in the runtime dir). `view` starts it with `setsid -f`, so `stop` doesn't close
it: it shows "off" and reconnects when the desktop comes back.

**Theme:** `~/.config/agent-desk/style.css` (under `$XDG_CONFIG_HOME` if set) sets
the pane's colours and corner radius. Start from the default,
[`src/pane/style.css`](src/pane/style.css), which lists every variable. An open pane
follows the file live. It is not a CSS engine: only those `--name: value` lines
count, and an unknown name or unreadable value is reported on stderr and skipped.

**Runner:** the field in the toolbar runs a command in the private session
(`run -- sh -c LINE`, with the private display and the host's config dirs), and
each window chip in the title bar focuses its window on click and closes it with
its × (terminals and other apps with no close button). These requests carry
`"user": true`, so `run`, `close`, `focus`, `kill` and `desktop` from the runner
skip the agent's claim and pause gates and are logged as "you". Like the history,
that is advisory: same uid, no security boundary.

The view server is one writable WayVNC for the whole session. Take over used to
restart it read-write, which dropped every viewer; now `view --control` only sets
`manual`, and the pane sends input only while `status.json` says manual. The
input server was already an unauthenticated writable socket in this 0700 dir,
so this adds no exposure.

History is `activity.jsonl` in the runtime dir (fresh per `start`), one line per
request: `who` is `agent` (with `by` = claim name), `you` (pause, resume, view,
runner requests, and the pane's own `note` requests: "clicked", "typed",
throttled) or `system`. Reads (`status`, `windows`) and bare `move` aren't
logged, a `move` is folded into the next click, `shot` logs once per 10 s (OCR
and wait-idle poll it), and a refused request carries its error. Attribution is
advisory: it follows the command, not the caller, so an agent that ran `resume`
or `note` would show as "you".

Input notes: ASCII goes as keysyms over RFB; other text (é, λ) goes through
`wtype` on the private display, since WayVNC drops keysyms outside its US keymap.
Ctrl/Alt chords are level-matched (Ctrl+Shift+z sends `Z`, Shift+Tab
`ISO_Left_Tab`), and a key's release sends the keysym its press sent. Super
chords stay with the host compositor. egui reports a key it can't name by its
physical key and still sends its text, so a special key followed by text in the
same frame is dropped (seen with wtype's keymap: `!` arrived as Tab). Keyboard
input goes to the desktop only while the view has focus (click it); the runner
field keeps its own keys. `AGENT_DESK_PANE_DEBUG=1` prints input events to stderr.

`agent-desk.desktop` launches the pane from an app launcher.

## Reach config

A session's Reach runs `src/session.zon`, built into the binary, and never reads
yours: click-to-focus, no rules, gaps or borders, and only binds that work there,
on the same keys as the host config (Super+1..9, Super+Shift+1..9, Super+Tab for a
terminal, focus, zoom, float, fullscreen, close). Every other chord, all Alt ones
included, reaches the app. Host binds used to come along: `Alt+Left` never reached
a browser, `Super+t` opened Zen on the real profile, and an edit between two
`start`s made `diff` compare different setups.

`start --real-config` runs a copy of `~/.config/reach/*.zon` instead (not
`monitors.zon`), to test Reach itself or whether a host bind swallows an app's
chord. It leaves out the brightness and reload binds and kitty's
`--single-instance`; binds that call the shell do nothing, but ones that start an
app (Zen, Signal) start it on its real profile. Both get `zz-agent-desk.zon`,
merged last: a private `.env`, no autostart, gamma or shake-to-find.

Reach runs with a private `XDG_CONFIG_HOME` (that is how it finds this config).
Apps must not inherit it: GTK reads dark mode from `$XDG_CONFIG_HOME/dconf/user`,
fontconfig and most apps read their settings there too. `run`/`obsidian` spawn
with the host config/cache dirs, and the override's `.env` hands the same to
Reach's own children (binds), plus the logging `xdg-open` shim in PATH.

`key` sends the shifted keysym for Shift chords (`Shift+q` → `Q`, `Shift+Tab` →
`ISO_Left_Tab`, US layout): WayVNC's `send_key_with_level` otherwise rewrites the
modifiers to the keysym's own level, so `Super+Shift+q` arrived as a bare `q`.

## Browser (`agent-desk browser`, `helpers/browser.py`)

A GUI Firefox on the private desktop, driven over Marionette (TCP 127.0.0.1,
port 2899 by default, because the certs workers own 2828+N on the same desktop; `--port` /
`AGENT_DESK_BROWSER_PORT` for others. `start` refuses a port that is already
taken, so it never drives another browser). The client
side (`helpers/browser.py`, run with `/usr/bin/python3`) talks to Firefox itself; the supervisor's
`browser` command is only its gate, so claims and pause apply as to input.
Each verb opens a Marionette session and deletes it. Adapted from the Marionette
driver in an earlier personal script and from Omarchy's `agent browser`. Facts
that cost time:

- Marionette takes **flat** session capabilities. The W3C form
  `{capabilities: {alwaysMatch: …}}` is accepted and ignored, so
  `unhandledPromptBehavior` stayed at "dismiss and notify" and every page alert
  was dismissed before `dialog` could see it.
- A killed Firefox loses cookies it hasn't flushed, which is a lost sign-in.
  `browser stop` quits through `Marionette:Quit`, or by closing its windows when
  it runs without Marionette, and kills only after 15 s.
- Google and Cloudflare refuse sign-in under Marionette (`navigator.webdriver`
  is true). `browser signin URL` restarts the profile plain, asks Miles to sign
  in under Take control, then restarts it with Marionette. Cookies persist.
- Each session sets `Marionette:SetContext content`: one left in chrome scope
  failed every command with "privileged scope" (certs NOTES).
- Control numbers are a `data-agent-ref` attribute on the element and a counter
  in `$runtime/browser-state-PORT.json` that only grows.
- Downloads go to `~/Downloads/agent-desk` (prefs in the profile's `user.js`).
- A page that clones a stamped element copies `data-agent-ref`, and a command
  killed after stamping never saved the counter; the listing restamps
  duplicates and starts above the highest number on the page.
- Guards (exit 4) cover `press --text`, `type` and `key`: secret fields are
  found by type, autocomplete and name/label words (camelCase split, so
  `userPassword` counts and "Passenger" doesn't); WebDriver key codes
  (U+E000-U+F8FF) inside text are refused, since `ElementSendKeys` would send
  them as Ctrl+V or Enter; Enter/Space on a focused destructive control, or
  Enter submitting a form whose submit button is one, need `--confirmed`.
  `js` bypasses all of it and is for setup and assertions only.
  `AGENT_DESK_SECRET_FIELDS=allow` lifts the secret guard for a runbook whose
  course simulations ask for sample passwords.

- `browser open` reads a URL as an address bar does: a scheme is kept,
  `/path` and `./path` are files, and `localhost[:port]`, single-label hosts
  (`router`), `.local`/`.lan`/`.home.arpa`, loopback, private, link-local and
  CGNAT IPv4 get `http://` (dev servers, homelab); anything else `https://`.
- `browser shot --control N|NAME` or `--sel CSS` (shadow roots, current
  frame) writes a PNG of that one element, scrolled into view. Marionette
  crops an element to the viewport; the output says so when it did.
- `browser fill Name=Ada Email=a@b.c Country=Norway Newsletter=on` (or
  `--json FILE|-`) resolves and checks every field before typing any, so a
  secret field or a bad value leaves the form untouched; each field is read
  back and a value a mask rewrote is a `MISMATCH` row and exit 1, with the
  rest still filled. Selects without the option, read-only fields and file
  choosers are refused up front too, as is changing a check box named like
  Delete or Pay without `--confirmed`. It never submits: `press` the button, which keeps the
  destructive-button guard in one place.
- `browser upload N|NAME|--sel CSS PATH…` sets files on an `<input type=file>`
  through `ElementSendKeys` (the native dialog can't be driven), also through
  a button or label that is the input's own label, and reads `files` back.
  A path outside `/tmp`, `~/Downloads/agent-desk` and a working directory
  inside `~` or `/tmp` (not `~` itself), or with a dot component (`.ssh`,
  `.env`), needs `--confirmed` (exit 4): it sends a local file to the page.
  Symlinks are resolved and the resolved path is what is sent; `TMPDIR` and
  the runtime dir don't count; a path with a newline is refused, because
  Marionette would split it into two files. `fill`/`press --text` refuse a
  file chooser.
- `browser hover N|NAME` moves the Marionette pointer onto a control and
  reports what appeared (menus, tooltips); it lasts until the next pointer
  action. `browser drag FROM TO` presses, moves in small steps and releases
  (sliders, pointer-event sortables); a `draggable=true` source gets
  synthesized HTML5 drag events instead, because Marionette's pointer actions
  never start an HTML5 drag. A drop target named like Delete needs
  `--confirmed`.
- `browser storage` lists the page's origin's cookies, localStorage,
  sessionStorage and IndexedDB by name (never values: they are often tokens);
  `storage clear [--cookies --local --session --idb] --confirmed` empties them
  (all four when none is named) for a clean test run. Clearing ends sign-ins,
  hence exit 4 without `--confirmed`. A database the page holds open can't be
  deleted from that page (the delete is blocked and dropped with it): clear it
  from another page of the same site. Cookies of other domains and service
  workers are untouched.
- `browser links` lists the page's links, images, styles, scripts and frames
  (shadow roots too); `links --check` reports the dead ones and exits 1:
  4xx/5xx, unreachable, a missing in-page `#fragment`, an image that didn't
  load, a missing `file://` target. Same-site URLs are checked with `fetch`
  inside the page (its cookies apply), HEAD then GET; 401/403/429 count as
  refused, not dead. Other hosts are contacted only with `--external`.
- `browser start --binary chromium [--extension DIR]…` drives Chromium instead
  of Firefox, with every verb unchanged. The choice lasts until that browser
  ends: the next plain `browser start` is Firefox again. Chromium runs with its DevTools port
  on 127.0.0.1 (as open to local processes as Marionette's port), and one
  chromedriver is attached to it for the browser's lifetime, so a dialog that
  opens between two commands is visible to the next one. `--extension` loads
  an unpacked extension at startup (repeatable; a different set restarts the
  browser). `browser extensions` lists the loaded ones with their ids (worked
  out from the path, the way Chromium does it) and their popup, options and
  service worker pages. chromedriver can't drive `chrome-extension://` tabs:
  it hides them, and `open` refuses those URLs. Test an extension through what
  it does on web pages (content scripts, injected UI). Chromium windows stop at
  500 px wide, so `viewport` and `responsive` need Firefox below that.
  chromedriver comes from `$AGENT_DESK_CHROMEDRIVER`, `PATH` or grabbit's bin.
- `browser console [--keep]` prints page errors, unhandled rejections, failed
  loads and `console.error`/`warn` since the last read. Every browser verb
  installs a hook in the page (its scripts run in the page's global, so it
  outlives the Marionette session) that writes to `sessionStorage`, which also
  survives a reload of the same site. It can't see what happened before the
  first verb touched the document, such as load-time errors: reload, then act.
- `browser net [--failed] [--match TEXT] [--body] [--keep] [--limit N]` lists
  the page's `fetch` and `XMLHttpRequest` calls since the last read, one per
  line: method, status (`ERR` for a network error), time, path, type and size.
  The same hook records them. Query strings show as `?…` and request bodies are
  never kept (a token in the path still shows). `--body` adds the first 300
  characters of each failed response; that text sits in the site's
  `sessionStorage` until read, where the page's own scripts can see it.
  `aborted` (cancelled by the page) and `redirect` (`redirect: 'manual'`) don't
  count as failed.
  Page loads, images and `sendBeacon` are not listed (use `links --check`).
- `browser report DIR [--no-links]` writes one folder of QA evidence for the
  current page (0600 files): `page.png` (full page), `console.txt`, `net.txt`,
  `links.txt` (`--check`), `controls.txt`, `page.txt` and `report.md` with a
  PASS/FAIL verdict on its third line; exit 1 when this page logged errors or
  has dead references. Failed requests are listed in `report.md` but don't
  change the verdict (an app can expect a 401). It keeps the console buffer (`console` still shows it)
  and refuses a non-empty DIR without `--force`. The console buffer spans the
  site, so entries carry their page: the verdict counts this page's only, and
  `console` labels other pages' entries.
- `browser a11y [--tab N] [--no-contrast] [--sel CSS] [--limit N]` audits the
  current frame (or one subtree) without fetching anything: `lang`, empty
  `title`, controls with no accessible name, fields with no label (placeholder
  only counts as none), images with no `alt`, text contrast under 4.5:1 (3:1
  large), skipped heading levels, duplicated ids that a label or ARIA points
  at, positive `tabindex` and focusables inside `aria-hidden`. Text over an
  image or gradient is counted as not judged. `--tab N` presses Tab N times
  from the start of the page (positive tabindex first, as the browser does)
  and lists the stops, flagging no focus ring (no outline or box-shadow),
  hidden stops and focus that doesn't move (a trap). Exit 1 on any finding.
  The Tab presses reach the page's own key handlers.
- `browser responsive DIR [--widths 360,390,768,1024,1440] [--height 900]
  [--full] [--force]` sets each width with `viewport`, saves `DIR/<width>.png`
  and prints what makes the page scroll sideways there: the overflow in px and
  up to three outermost elements past the right edge (`div.hero > img
  (414px)`). Content in its own scroller (`overflow-x` other than visible) and
  `position: fixed` elements don't count. Exit 1 when any width overflows. The
  viewport goes back to the one set before, or fills the screen.
- `browser wait` polls every 0.3 s until all of `--text`, `--gone`, `--control`,
  `--url` and `--sel` (CSS, through shadow roots, in the current frame) hold,
  then lists the controls in view; on timeout (default 10 s, at most 300) it
  exits 3 with the conditions still missing and the page's last lines. Use it
  after a `press` or `key` that starts async work instead of `sleep`. A dialog
  opening mid-wait exits 3 naming it.

- `browser viewport WxH` sizes the page in CSS px (390x844 for a phone) by
  floating the window through reach's `geometry`: the chrome is measured as
  window size sent minus `innerWidth/Height` and corrected, because
  `outerWidth` includes the client-side shadow. Firefox's toolbars hold the
  window at 500 px or wider, so `start` writes a `userChrome.css` dropping
  those minimums (only when the profile has none of its own).
  It measures the top document even with a `frame` chosen, and exits 1 when
  the window won't take the size (page zoom). `viewport reset` fills the
  screen; the window stays floating. No DPR or touch
  emulation: those need chrome-scope JS, which needs
  `MOZ_REMOTE_ALLOW_SYSTEM_ACCESS`, and that lets any local process on the
  Marionette port run code as the user.

Each verb's history line comes from the helper, built from the command line
alone: "Pressed 'Save' on localhost:3000/settings", "Filled 'Name', 'Email'
on signup.html". Typed text, field values, script source and query strings
never appear; the supervisor strips control characters and caps it at 100.

`agent-desk ask MESSAGE [--wait]` sends a critical notification with View and
Take control buttons; with `--wait` it blocks until Resume.

## Claims, links, recording

A claim (`claim NAME [IDLE_S]`, default 300 s idle) makes input, `clip`,
`record`, `run`/`obsidian` and window commands refuse callers without its
token (`AGENT_DESK_CLAIM`, sent with every request). `status` shows the holder.
View/pause/resume/stop stay the user's and are never gated.

Apps started by `run`/`obsidian` get `~/.local/state/agent-desk/bin` first in
PATH, holding an `xdg-open` that appends to `opened.log` (Electron's link
opening goes through it). It lives in state, not the runtime dir, because
`/run/user` is mounted noexec; `start` refuses if apps would not resolve it.
An unshimmed `xdg-open` once started a second Zen on the real profile inside
the private desktop ("Close Zen" dialog).

## Runtime and control

Default runtime is `$XDG_RUNTIME_DIR/agent-desk`, with private Wayland, Reach,
D-Bus, AT-SPI, VNC and command endpoints below it. Directories are mode 0700.
`AGENT_DESK_RUNTIME` selects another instance and is exported to its children.
WayVNC listens only on Unix sockets; no TCP listener or clipboard bridge is
configured. Private D-Bus activation is updated inside the new bus, never the
host bus.

`status --json` includes running/paused/manual status, all managed windows,
owned process summaries and the loaded Reach PID/starttime/binary SHA-256.
`status.json` is also published for the widget without subprocess polling. `build` is the
supervisor's own binary (a hash), and `status --json` adds `outdated`: an update replaces the
binary but never a session that is already running, so `status` and `start` say when to restart.

**State is pushed.** The supervisor sleeps until something happens: Reach's state socket
(`session/reach.sock`) says a window, title, focus or desktop changed, a pidfd says an app
exited. It then sends every `watch` client one whole state, so a client that connects late
or reads slowly has nothing to replay. The pane and every `wait` use this. What nothing announces (a move
or resize, a lapsed claim) is picked up within a second. A supervisor from before `watch`
is polled instead.
Logs (fresh on every `start`; they used to append across sessions) are `supervisor.log`, `river.log`, `input.log`, `view.log`, `viewer.log`, `activity.jsonl`
and one `app-PID.log` per launch (`logs PID`) in that runtime directory. `error.json` records startup failures.

Commands:

| Command | Purpose |
| --- | --- |
| `start [--real-config] [--reach PATH] [--wayvnc PATH] [--width N --height N]` | Idempotent startup; default 1920×1200, scale 1, agent Reach defaults |
| `do STEP , STEP , …` | Several commands in one call, separated by a lone comma. Stops at the first that fails, says which did not run, and ends with a `look` |
| `run [--wait-window TEXT [--timeout S]] [--throwaway] [--offline] -- COMMAND …` | Start an app using the private session environment; prints its PID. With `--wait-window`, waits for a new window whose appId/title contains TEXT and prints `PID WINDOW_ID`; if the app exits non-zero first, fails at once with the exit code (or signal) and the end of its log, instead of timing out. `--throwaway` and `--offline`: see below |
| `changes PID` | What a `--throwaway` app added, changed or deleted in its copy of the home, and where the copies are |
| `logs PID [--tail N]` | The last N (40) lines of an app's stdout/stderr (`app-PID.log`) |
| `obsidian [--plugin-dir PATH] [--wait-window TEXT]` | Real vault, private profile + `.obsidian-agent` config, plugin copy |
| `obsidian-reload [--plugin-dir PATH]` | Copy the plugin build again and reload it in the running private Obsidian |
| `obsidian-cli COMMAND …` | Direct checked private Obsidian Unix CLI connection |
| `windows [--json]` / `focus ID` | Discover and select managed windows |
| `desktop N` / `send ID N` | Select desktop 1–9 / move a window to one |
| `geometry ID X Y W H` | Float and place a window using output-local geometry |
| `close ID` | Ask the named app window to close |
| `shot [--cursor] [--desktop N] [--window ID] PATH` | Capture the virtual output (or one visible window, or another desktop) using grim |
| `look [PATH] [--full] [--text] [--scale F] [--timeout S]` | What an action did, in one call: waits until the screen settles (120 ms still), writes only the part that changed since the last look and where it is, and lists the windows. `--text` adds its OCR text. An app that takes longer than 0.4 s to react needs a `wait` first |
| `watch [--json]` | The state now and on every change until the desktop stops: a summary line, or with `--json` one whole state per line |
| `wait window TEXT` / `gone TEXT\|ID` / `exit PID` / `unclaimed` / `resumed` `[--timeout S] [--exact]` | Return the moment it is so (`exit` prints the code); on timeout exit 1 and say how things stand |
| `wait-window TEXT [--timeout S]` | Print the id of a window whose appId/title contains TEXT |
| `clip set TEXT` / `get` / `types` / `clear` `[--type MIME]` | The private clipboard (wl-copy/wl-paste); never bridged to the host |
| `record start PATH` / `record stop` | wf-recorder video of the output |
| `claim NAME [IDLE_S]` / `unclaim` | Exclusive input lease; prints `export AGENT_DESK_CLAIM=…` |
| `opened` | Links/`xdg-open` calls apps made (logged by a shim, never opened) |
| `obsidian-reveal PATH` | Reveal a vault file in the private Obsidian's explorer; print its row's X Y |
| `kill PID` | End an app `run`/`obsidian` launched (its process group); `close` only asks |
| `wait-idle [--timeout S] [--quiet S] [--threshold F] [--window ID \| --region X Y W H]` | Until frames stop changing (a caret blink is under the threshold) |
| `compare A B [--tolerance F] [--level N] [--diff OUT]` | Pixel diff (PIL); exit 1 above tolerance; diff = changes in red |
| `find-text TEXT [--window ID] [--all]` | OCR (tesseract, `app-text/tesseract`): screen `X Y` of a phrase |
| `ocr [--window ID \| --region X Y W H] [--psm N]` | OCR: print the text, spacing kept |
| `move X Y` / `click [left\|middle\|right]` | Absolute pointer and buttons |
| `click [BUTTON] X Y [--force]` | Refuses (exit 3) when that spot changed since the last `look`, unless `--force` |
| `click [BUTTON] --text TEXT [--window ID] [--timeout S]` | Find it by OCR and click it; refuses, with their places, when there are several |
| `scroll up\|down\|left\|right [COUNT]` | Scroll through virtual pointer events |
| `drag X1 Y1 X2 Y2` | Left-button drag |
| `type -- TEXT` | Literal multiline/Unicode keyboard input through wtype. An X11 window gets real US-layout keys instead, and refuses other characters: `clip set` and `key Ctrl+v` |
| `type --keycodes [--hold MS] [--delay MS] -- TEXT` | ASCII as US-layout keys with real Shift, for remote consoles that read keycodes |
| `key [--repeat N] [--hold MS] [--delay MS] CHORD …` / `key --down KEY` / `key --up KEY` | XKB key names/chords, several per call |
| `release` | Release held agent keys/buttons |
| `controls [--find TEXT] [--app NAME] [--all]` | The buttons, fields and menus of native apps and Chromium pages, numbered. A number stays with its control and never comes to mean another |
| `press NAME\|N [--action A] [--confirmed]` | Use one, whatever covers it, and report what changed. One that may lose data needs `--confirmed` (exit 4) |
| `fill NAME=VALUE …` | Fields, checkboxes (`on`/`off`) and numbers, each read back. Never a password field |
| `text [--all] [PID]` | The exact text of a kitty started with `run`, with `--all` its scrollback too: no OCR |
| `a11y apps` / `a11y tree --depth N` | Read the private accessibility tree |
| `view [--control] [--no-open]` | Open the pane, or only prepare the socket |
| `pane` | The viewer/control window |
| `pause` / `resume` / `stop` | Ownership and lifecycle |

**Throwaway home.** `run --throwaway` gives the app an overlay (bubblewrap): it reads the real
home, its writes land in the session's runtime directory, `changes PID` lists them, and
`stop` deletes them. It has its own D-Bus, so services that write settings stay inside too.
Only the home is covered: `/tmp` and other mounts are the real ones, so it protects against
mess, not malice. Changing the same files in the real home meanwhile is undefined. `--offline`
takes the network away, localhost included. Apps from a grabbit environment (Chromium, Nemo)
set up their own sandbox and are refused in both.

Held agent input expires after five seconds. Commands are serialized and fail
when paused or when an endpoint is missing; there is no host-input fallback.
Window IDs are valid only within their Reach process. A WM acknowledgement is
not proof that an application rendered/saved; verify its state and saved files.

## Obsidian

`obsidian` opens the real vault (`$AGENT_DESK_VAULT`, else the one your Obsidian has open, else `~/notes`) in a private Electron profile
(`~/.local/state/agent-desk/obsidian`) whose per-device config folder override
(localStorage `<vaultId>-config`) is `<vault>/.obsidian-agent`. Files are the real
ones; the host app's `.obsidian` (workspace, installed plugin builds) is never
written. Before each launch with no private Obsidian running, the real `.obsidian`
is copied over `.obsidian-agent` without `workspace*.json` or sync conflicts
(symlinked plugins are copied as files); the given plugin build is then installed
there and enabled. `plugin-build.json` records source, version, vault and hashes.
Without `--plugin-dir` the plugin is the last one installed, else none; a `--plugin-dir` without `manifest.json` and `main.js`
is an error, not a launch without the plugin. `styles.css` is optional.

`obsidian-reload [--plugin-dir PATH]` is the edit-build-test loop without a
restart: it copies the build again and, in the running private Obsidian,
disables the plugin, re-reads manifests and enables it, then checks that it
loaded (`reloaded my-plugin: loaded 1.7.1`).
If the vault syncs (Syncthing, git), ignore `/.obsidian-agent` there.

The override must exist before the vault first opens in the profile, or Obsidian
uses and rewrites the real `.obsidian`. The first launch therefore opens the
scratch vault `~/.local/state/agent-desk/vault`, sets the override and plugin
trust (`enable-plugin-<vaultId>`), quits cleanly (a killed renderer loses
unflushed localStorage), and reads both back in a second, fresh process. Every
later launch first re-reads them from the scratch vault (~4 s) and only then
opens the vault; a mismatch rewrites and re-verifies them, or refuses.

```sh
agent-desk obsidian-cli eval 'code=JSON.stringify({vault:app.vault.adapter.basePath,configDir:app.vault.configDir,file:app.workspace.getActiveFile()?.path})'
```

The CLI socket must belong to a live Obsidian process group started by this
supervisor. Electron rewrites its environment/title memory, so `/proc/environ`
is not used to identify the Obsidian instance. AT-SPI works for the tested GTK
app; this Electron build did not register an AT-SPI app even when renderer
accessibility was enabled. Use the checked CLI/DOM for assertions and actual
mouse/keyboard input for the interaction under test.

This is not a security sandbox. The host remains the same user and shares
files, CPU and GPU. Use separate profiles for other single-instance apps.

## Builds and the river cursor compatibility issue

Reach changes are in `~/Projects/reach` (`src/agent.zig`). Agent protocol 1 is opt-in through `REACH_AGENT_SOCKET`;
the normal WM is not restarted or given a command endpoint. The old panel socket
remains read-only. Same-UID checks, bounded packets and a small command grammar
apply to the new endpoint; it has no shell-execution command.

```sh
cd ~/Projects/reach
zig build --system zig-pkg -Doptimize=ReleaseSafe
zig build test --system zig-pkg --summary all
```

The wrapper uses the installed `/usr/bin/reach` (`gui-wm/reach-9999`), which
carries the agent socket. To try a local build, pass it explicitly with
`agent-desk start --reach PATH`; the live ebuild builds upstream source, not the
local working tree.

river 0.4.8 + wlroots 0.20.2 panics on WayVNC 0.10.1's separate cursor-capture
session. The trace ends at `get_capture_session` and river's `Server.zig`
assumes that capture sources are outputs or managed windows, not cursors.
The small private compatibility build skips separate cursor capture only when
`WAYVNC_NO_CURSOR_CAPTURE` is set; `-r` embeds the cursor in the captured output.
The installed `/usr/bin/river` and `/usr/bin/wayvnc` are unchanged.

```sh
python3 scripts/build-wayvnc.py
```

The helper uses the cached Portage WayVNC 0.10.1 archive, builds against installed
libraries without downloading anything or invoking Git, and records source and
binary hashes plus the license beside the executable. The default executable
is `~/.cache/agent-desk/wayvnc-compat/wayvnc`. A different source version requires
reviewing the compatibility patch. Required packages installed in @world are
`gui-apps/wayvnc` and `gui-apps/wtype`.

Literal typing reserves wtype's first generated keycode with an unheld Escape
release; this was needed to preserve leading spaces in the tested Electron
editor. Chords and persistent pointer input use the private VNC input client.
No kernel uinput device is used.

The `session-signal` helper (in the dotfiles, not here) resolves Reach through the current environment's
state socket, validates peer UID and process identity, and uses pidfds for a
specific Reach/river signal. Logout and Reach reload callers use this instead
of broad process-name signals. `session-signal river TERM --check` reports its
target without signalling it.

## Verification

```sh
python3 tests/unit.py   # no desktop needed
cargo build --release && agent-desk start && agent-desk move 0 0
AGENT_DESK_BIN=target/release/agent-desk /usr/bin/python3 tests/smoke.py
python3 tests/sessions.py --browser   # its own runtime base; --reach PATH also tests `send`
```

This starts a real GTK app only in the existing private desktop, exercises
Unicode text, chords, pointer/drag/scroll, geometry, hidden desktops, screenshots,
manual handoff (the view server must survive it) and private accessibility, then closes its
window. It saves screenshots and a JSON result under `/tmp/agent-desk-smoke-*`.
It refuses to take over an initially paused session. Park the pointer first: a pointer
left over the app window adds a motion event that fails the scale check. The pane
was tested inside a second disposable desktop, without opening a host window. doc-works opened, edited and saved its copied `.docx` fixture,
including literal spaces/Unicode, with the source fixture unchanged.
