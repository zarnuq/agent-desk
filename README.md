# agent-desk

A second, headless desktop for agents. An agent runs real GUI apps there, with
its own screen, mouse, keyboard and clipboard, while you keep using yours. Watch
it in a window, take over when you want, and hand it back.

One Rust binary holds the command line, the supervisor that owns each desktop, the browser and
native-app drivers, and the viewer (`agent-desk pane`). Each desktop is a river compositor with the
Reach window manager, on Wayland.

- [Quick start](#quick-start) · [Install](#install) · [Sessions](#sessions) · [Pane](#the-pane)
- [Commands](#commands) · [Browser](docs/browser.md) · [Obsidian](#obsidian) · [Settings and
  files](#settings-and-files)
- [Limits](#limits) · [Troubleshooting](#troubleshooting) · Working on the code:
  [CLAUDE.md](CLAUDE.md)

## Quick start

```sh
agent-desk start
agent-desk run --wait-window kitty -- kitty   # prints PID and window id
agent-desk type -- 'echo hello'
agent-desk key Return
agent-desk look /tmp/after.png                # waits for the screen to settle, saves what changed
agent-desk pane                               # watch it, or take over
agent-desk stop
```

`agent-desk --help` lists every command, `agent-desk browser --help` the browser ones, and
`COMMAND --help` explains one. `agent-desk doctor` checks what is installed.

## Install

Needed to run:

- river, and a Reach with the agent socket (`REACH_AGENT_SOCKET`)
- the patched WayVNC, built below
- grim, wtype, wlr-randr, wl-clipboard, dbus-run-session, gdbus

Needed only for some commands:

| For | Install |
| --- | --- |
| `ocr`, `find-text`, `click --text` | tesseract |
| `record` | wf-recorder |
| `run --throwaway`, `run --offline` | bubblewrap |
| `controls`, `press`, `fill`, `a11y` | at-spi2-core |
| `browser` | Firefox, or Chromium with chromedriver |
| `text` | kitty |
| `obsidian` | Obsidian |

Building links libxkbcommon. The WayVNC build script needs Python 3; nothing else does.

```sh
cargo build --release && install -m755 target/release/agent-desk ~/.local/bin/
install -m644 agent-desk.desktop ~/.local/share/applications/
python3 scripts/build-wayvnc.py
scripts/build-river.sh          # wants zig 0.17; takes about three minutes
agent-desk completions zsh > ~/.local/share/zsh/site-functions/_agent-desk   # any folder in $fpath
```

`build-wayvnc.py` builds a private WayVNC in `~/.cache/agent-desk/wayvnc-compat/`; `start`
refuses to run without it. It uses the WayVNC 0.10.1 source archive Portage already
has in `/var/cache/distfiles` (`--archive PATH` for another place), downloads
nothing and leaves `/usr/bin/wayvnc` alone.

`build-river.sh` does the same for river 0.5.2, with one fix: a window that closes before it was
first drawn ends the stock one, and every app of the session with it. It can be left out. Sessions
use the result (`~/.cache/agent-desk/river/`) while its version is the installed one;
`agent-desk doctor` says when to build it again.

With grabbit, which builds `main` (`grabbit update agent-desk` after a push):

```yaml
github:
  agent-desk: { src: zarnuq/agent-desk, ref: main, build: "cargo build --release --locked && cp target/release/agent-desk $OUT/" }
```

An update doesn't touch desktops that are already running. `status` and `start`
say when one should be restarted.

## Sessions

Each session is a desktop of its own: screen, input, clipboard, D-Bus, claim,
history and browser. Commands without a name use `main`. An idle session costs
about 100 MB and starts in 0.2 s.

```sh
agent-desk -s fix-42 start                 # any command takes -s NAME (or $AGENT_DESK_SESSION)
agent-desk -s fix-42 browser open localhost:3000
agent-desk sessions [--json]               # what runs, who has it
agent-desk -s old,new run -- ./app --demo  # one command in each at once, output prefixed "old| "
agent-desk -s all shot /tmp/{}.png         # {} becomes the session's name; all = every running one
agent-desk diff old new --diff /tmp/d.png  # exit 1 when they differ
agent-desk -s fix-42 stop; agent-desk -s fix-42 remove   # remove drops its logs
```

- **Names:** up to 24 of `a-z 0-9 - _`, not starting with `-`; not `all`.
- **Which one:** `-s` comes before the command and outranks `AGENT_DESK_SESSION`, which
  outranks `AGENT_DESK_RUNTIME`. Inside a session, a plain `agent-desk` means that session.
- **Profiles:** browser and Obsidian profiles are per session, so a new name starts
  signed out. `remove` keeps them; `remove --profiles` deletes them, sign-ins included.
- **Files are shared:** two sessions editing one file race like any two programs.
- **Claims:** `-s a,b claim NAME` prints one `AGENT_DESK_CLAIM` that holds both tokens.

`diff A B` compares pixels and window lists (app, title, geometry, desktop). Its tolerance is 0: one
machine renders both, and a whole extra line of terminal text is under 0.1% of the screen. `--mask X
Y W H` (repeatable) blanks a clock, `--timeout S` waits for the slower side, `--text` also compares
OCR text. The pointer counts, so put it in the same place in both.

**Sessions or desktops?** A session has one keyboard focus, one pointer and one visible
desktop, so use a session per task, agent or variant. Desktops 1-9 inside a session keep
one task's windows full size (app on 1, browser on 2, logs on 3).

## The pane

`agent-desk pane` opens one window for all sessions; launching it again changes nothing.
`agent-desk.desktop` puts it in your app launcher; its app id is `agent-desk-pane`.

| | |
| --- | --- |
| **Tabs** | One per session: **Ctrl+Alt+1..9** or **Ctrl+Alt+PageUp/PageDown**, **+** starts one, × removes a stopped one. The square is green while the agent works, mauve while you drive, peach when stopped, red when a part of the desktop died |
| **Views** | **Single**; **Grid**, every running session live; **Compare**, two side by side with differing pixels marked and counted |
| **Take over / Hand back** | Or **Ctrl+Alt+Space**, also while you type into the desktop. In Compare, **Drive both** sends your input to both |
| **Window row** | Grouped by desktop. A number shows that desktop, a click on a window focuses it, × closes it, a right click sends it to another desktop |
| **Runner** | Runs a command in the session, or picks an app from **Apps**. One that fails at once says why |
| **History**, **Logs** | What the agent, you and the system did; any log of the session |
| **Stop / Resume agent**, on/off switch | Hold the agent's input; start or stop the desktop |

- Closing the pane while you have control leaves the agent paused: `agent-desk resume`.
- The pane stays open when a desktop stops, and reconnects when it comes back.
- `agent-desk -s NAME view` raises that session's tab, unless you are driving another.
- Super chords stay with your own desktop. Keys go to the agent's desktop only while its
  view has focus: click it first.

**Theme:** copy [`src/pane/style.css`](src/pane/style.css) to `~/.config/agent-desk/style.css`
and change its colours or corner radius. An open pane follows the file live. Only those
`--name: value` lines count; anything unknown is reported on stderr and skipped.

## Commands

### Desktop and control

| Command | Purpose |
| --- | --- |
| `start [--real-config] [--reach PATH] [--wayvnc PATH] [--width N --height N]` | Start the desktop, or do nothing if it runs. Default 1920×1200, scale 1 |
| `status [--json]` | Running, paused, who holds the claim, windows, processes; `outdated` when the binary was updated since this session started |
| `watch [--json]` | The state now and on every change until the desktop stops: a summary line, or with `--json` one whole state per line |
| `pause` / `resume` / `stop` | Hold the agent's input, give it back, close the desktop and its apps |
| `view [--control] [--no-open]` | Open the pane; `--control` also pauses the agent and gives you mouse and keyboard |
| `pane` | The viewer and control window |
| `sessions [--json]` / `-s NAME remove [--profiles]` / `diff A B` | See [Sessions](#sessions) |
| `claim NAME [IDLE_S]` / `unclaim` | Exclusive input lease; prints `export AGENT_DESK_CLAIM=…` |
| `--as NAME COMMAND …` | Act under the claim NAME, taking it when it is free. Nothing to export, so it works when each command runs in a new shell |
| `history [N] [--json]` | The last N (20) things the agent, you and the system did here |
| `doctor` | What agent-desk needs from this machine, and what is missing |
| `help [COMMAND]` / `completions zsh` | The list of commands, or one's options / completions for zsh |
| `ask MESSAGE [--wait] [--timeout S] [--control-only]` | Send you a critical notification with View and Take control buttons (`--control-only` leaves View out); `--wait` blocks until Resume |

**Claims.** `eval "$(agent-desk claim my-task 120)"` makes input, app and window commands
refuse everyone without the token, until `unclaim` or 120 s without use (default 300,
10 to 3600). Looking stays open to all, except `shot --desktop`, which switches desktops
for a moment. View, pause, resume and stop stay yours and are never refused.

### Apps and windows

| Command | Purpose |
| --- | --- |
| `run [--wait-window TEXT [--timeout S]] [--throwaway] [--offline] -- COMMAND …` | Start an app using the private session environment; prints its PID. With `--wait-window`, waits for a new window whose appId/title contains TEXT and prints `PID WINDOW_ID`; if the app exits non-zero first, fails at once with the exit code (or signal) and the end of its log, instead of timing out. `--throwaway` and `--offline`: see below |
| `changes PID` | What a `--throwaway` app added, changed or deleted in its copy of the home, and where the copies are |
| `ps [--json]` | The apps started here, running and exited, with their exit codes |
| `logs [PID] [--tail N] [--follow]` | The last N (40) lines of an app's stdout/stderr, the newest app's without PID; `--follow` keeps printing until it exits |
| `kill PID` | End an app `run`/`obsidian` launched (its process group), by force after 3 s; `close` only asks |
| `opened` | Links and files apps tried to open in another app: logged, never opened. A link is logged without its query, fragment and sign-in |
| `windows [--json]` / `focus ID` | List windows / focus one, going to its desktop |
| `desktop N` / `send ID N` | Select desktop 1–9 / move a window to one |
| `geometry ID X Y W H` | Float and place a window using output-local geometry |
| `close ID` | Ask the named app window to close |
| `text [--all] [--wait TEXT [--timeout S]] [PID]` | The exact text of a kitty started with `run`, with `--all` its scrollback too: no OCR. `--wait` returns once it contains TEXT |

Window ids are valid until the session restarts. What an app opens in another app, a link or a
double-clicked file, goes to a log (`opened`) and not to your browser or Obsidian, which would
start on their real profiles. To see a file, `run` a viewer on it. An app you pick yourself, as in
a file manager's Open With, does start.

**Your own apps.** `run` starts anything, on your real profiles. Firefox, Chromium, Thunderbird,
Obsidian and programs like them open a profile only once. While you have yours open, `run` says so
instead, because the window would come up on your desktop. For websites use
`browser start --signed-in`, which has a copy of your sign-ins; for notes, `obsidian`. The keyring
is out of reach here, so a Chromium that locked its cookies with it starts signed out, and may drop
those cookies for good: give it `--user-data-dir=DIR`.

**Keys and passwords.** Secret fields are never filled, and listings leave out what they hold.
Whatever prints text (`browser`, `controls`, `text`, `ocr`, `clip get`, `logs`) shows `[hidden key]`
for private keys and for tokens with a known look: GitHub, GitLab, OpenAI, Anthropic, AWS, Google,
Slack, Stripe, npm and the like, and JSON web tokens. It can't know others, and a screenshot shows
all that is on the screen. `AGENT_DESK_SECRET_FIELDS=allow` turns both off.

**Throwaway home.** `run --throwaway` lets an app read your real home while its writes land in the
session's runtime directory. `changes PID` lists them and `stop` deletes them. Only the home is
covered: `/tmp` and other mounts are the real ones, so it protects against mess, not malice. Don't
change the same files in the real home meanwhile. The copies are in memory, so not for an app that
writes gigabytes. `--offline` takes the network away, localhost included, and gives the app a D-Bus
of its own; programs outside that it reaches through a socket file still have the network. Apps from
a grabbit environment (Chromium, Nemo) set up their own sandbox and are refused in both.

### Looking and waiting

| Command | Purpose |
| --- | --- |
| `do STEP , STEP , …` / `do --file PATH` | Several commands in one call, separated by a lone comma, or one per line in a file (`-` is stdin). How all of them are typed is checked before the first one runs. Stops at the first that fails, says which did not run, and ends with a `look`. A `type` after another step waits for the screen to settle, so it lands in the field or dialog that step opened. `'\,'` is a comma that separates nothing |
| `look [PATH] [--full] [--text] [--scale F] [--timeout S]` | What an action did, in one call: waits until the screen settles (120 ms still), writes only the part that changed since the last look and where it is, and lists the windows. `--text` adds its OCR text. An app that takes longer than 0.4 s to react needs a `wait` first |
| `wait window TEXT` / `gone TEXT\|ID` / `exit PID` / `text TEXT` / `unclaimed` / `resumed` / `SECONDS` `[--timeout S] [--exact]` | Return the moment it is so (`exit` prints the code, `text` reads the screen by OCR and prints X Y); on timeout exit 1 and say how things stand |
| `wait-window TEXT [--timeout S] [--exact]` | Print the id of a window whose appId or title contains TEXT |
| `wait-idle [--timeout S] [--quiet S] [--threshold F] [--window ID \| --region X Y W H]` | Until frames stop changing (a caret blink is under the threshold) |

### Mouse, keyboard and clipboard

| Command | Purpose |
| --- | --- |
| `move X Y` / `click [left\|middle\|right]` | Absolute pointer and buttons |
| `click … [--double \| --triple] [--with KEYS]` | Several clicks, or one with `Ctrl` or `Ctrl+Shift` held |
| `click [BUTTON] X Y [--force]` | Refuses (exit 3) when that spot changed since the last `look`, unless `--force` |
| `click [BUTTON] --text TEXT [--window ID] [--timeout S]` | Find it by OCR and click it, as whole words if it is there as such (`OK`, not `BOOK`); refuses, with their places, when there are several |
| `scroll up\|down\|left\|right [COUNT] [--at X Y]` | Scroll where the pointer is, or at X Y |
| `drag X1 Y1 X2 Y2` | Left-button drag |
| `type -- TEXT` | Literal text, lines and Unicode included, up to 4000 characters. An X11 window takes only what a US keyboard has, and Chromium cuts emoji: use `clip set` and `key Ctrl+v` there |
| `type --keycodes [--hold MS] [--delay MS] -- TEXT` | ASCII as US-layout keys with real Shift, for remote consoles that read keycodes |
| `key [--repeat N] [--hold MS] [--delay MS] CHORD …` / `key --down KEY` / `key --up KEY` | XKB key names/chords, several per call |
| `release` | Release held agent keys/buttons |
| `clip set TEXT` / `get` / `types` / `clear` `[--type MIME] [--file PATH] [--out PATH]` | The private clipboard (wl-copy/wl-paste); never bridged to the host. `--file` sets it from a file of any type, `--out` saves it to one |

Held keys and buttons are released after five seconds without input.

### Screen

| Command | Purpose |
| --- | --- |
| `shot [--cursor] [--scale F] [--desktop N] [--window ID \| --region X Y W H] PATH` | Screenshot of the screen, one visible window or a region. `--desktop N` shows that desktop for a moment, then comes back. The pointer is in it, as this kind of output has no layer for it: `move 0 0` first when it is in the way |
| `record start PATH` / `record stop` | wf-recorder video of the output |
| `compare A B [--tolerance F] [--level N] [--mask X Y W H] [--diff OUT]` | Pixel diff of two images, and where they differ; exit 1 above the tolerance (0.002 of the pixels); `--mask` (repeatable) blanks a clock, `--diff` paints the changes red |
| `find-text TEXT [--window ID] [--all] [--timeout S]` | OCR: the screen `X Y` of a phrase; exit 3 when it isn't there |
| `ocr [--window ID \| --region X Y W H] [--psm N]` | OCR: print the text, spacing kept |

### Native apps

These use the app's accessibility tree instead of pixels.

| Command | Purpose |
| --- | --- |
| `controls [--find TEXT] [--app NAME] [--all]` | The buttons, fields, rows and menus of native apps and Chromium pages, numbered, the window in front first. `--find` looks in names and values. A number stays with its control and never comes to mean another. A field without a name goes by its label. Of a long table it lists what is on screen |
| `press NAME\|N [--action A] [--confirmed]` | Use one, whatever covers it, and report what changed: windows, controls, labels, and how the app ended if it did. A row, cell or tab is selected and gets the focus. Of several with one name it takes the one in the window in front, and whole words of a longer name only count there. Nothing behind a dialog that waits for an answer can be pressed. One that may lose data, by its name or as the answer to such a question, needs `--confirmed` (exit 4). `#7` is always number 7 |
| `fill NAME=VALUE …` | Fields, checkboxes (`on`/`off`), numbers and GTK 3 drop-downs, each read back. All are checked before the first is changed. Never a password field. A spreadsheet cell takes only typing: `press C2`, then `type` |
| `a11y apps` / `a11y tree [--depth N] [--limit N]` | Read the private accessibility tree; `left_out` counts nodes past the limit (300) |

### Obsidian

| Command | Purpose |
| --- | --- |
| `obsidian [--plugin-dir PATH] [--wait-window TEXT]` | Real vault, private profile + `.obsidian-agent` config, plugin copy |
| `obsidian-reload [--plugin-dir PATH]` | Copy the plugin build again and reload it in the running private Obsidian |
| `obsidian-cli COMMAND …` | Direct checked private Obsidian Unix CLI connection |
| `obsidian-reveal PATH` | Reveal a vault file in the private Obsidian's explorer; print its row's X Y |

```sh
agent-desk obsidian --plugin-dir ~/code/my-plugin
agent-desk obsidian-reload      # after each build
```

This opens your **real vault**, so notes are the real ones. The vault is
`$AGENT_DESK_VAULT`, else the one your Obsidian has open, else `~/notes`. App settings are
separate: a private profile, and a config folder `.obsidian-agent` in the vault
(`.obsidian-agent-NAME` for a named session). Your `.obsidian` is copied into it before
each launch and never written. If the vault syncs (Syncthing, git), ignore `/.obsidian-agent*`.

- `--plugin-dir` needs `manifest.json` and `main.js`; `styles.css` is optional. Without it
  the last installed plugin is used, if any.
- `obsidian-reload` copies the build again, reloads the plugin and checks that it loaded
  (`reloaded my-plugin: loaded 1.7.1`).

### Exit codes

0 done, 1 failed, timed out or (for `diff` and `compare`) different, 2 for bad arguments, 3 for
not found, stale or ambiguous, 4 for refused until `--confirmed`.

## Settings and files

| Variable | Meaning |
| --- | --- |
| `AGENT_DESK_SESSION` | Session for commands without `-s` |
| `AGENT_DESK_CLAIM` | Claim token, set by `eval "$(agent-desk claim …)"` |
| `AGENT_DESK_RUNTIME` | Another runtime directory, with its own `main` and sessions |
| `AGENT_DESK_VAULT` | Vault for `obsidian` |
| `AGENT_DESK_BROWSER_PORT`, `AGENT_DESK_CHROMEDRIVER`, `AGENT_DESK_SECRET_FIELDS` | See [the browser guide](docs/browser.md#settings) |

| Path | Holds |
| --- | --- |
| `$XDG_RUNTIME_DIR/agent-desk/` | `main`: sockets, `status.json`, logs. Named sessions in `sessions/NAME/` |
| `~/.local/state/agent-desk/` | Browser and Obsidian profiles; named sessions in `sessions/NAME/` |
| `~/.config/agent-desk/style.css` | Pane theme |
| `~/.config/agent-desk-mimeapps.list`, `~/.local/share/agent-desk/opened`, `~/.local/share/applications/agent-desk-opened.desktop` | Written by `start`; what makes `opened` work. Apps outside a session ignore them |
| `~/.cache/agent-desk/wayvnc-compat/`, `~/.cache/agent-desk/river/` | The private WayVNC and river |

**Window manager.** Sessions don't read your Reach config, only its `colors.zon`, at `start`: the
window with the keys has a border in your theme's colour where it meets another. The config is a
built-in one with click-to-focus, no rules, and a few binds: Super+1..9, Super+Shift+1..9,
Super+Tab for a terminal, focus, zoom, float, fullscreen, close. Every other chord reaches
the app. `start --real-config` uses a copy of `~/.config/reach/*.zon` instead, to test Reach
itself or a bind of yours. With it, binds that start an app (Zen, Signal) start it on its
real profile.

**Environment.** Apps get the environment `start` was run in, without what leads back to your own
desktop: `BROWSER` (it names the logger instead), `SSH_AUTH_SOCK`, `TMUX`, kitty's remote control
and agent-desk's own variables. For git over ssh in a desktop terminal, `run env SSH_AUTH_SOCK=…
kitty`.

**Logs** are in memory too: one that grows past 16 MB is cut to its last MB, the history past 2 MB.

**For a bar or script.** `status.json` in a session's runtime directory is its whole state,
replaced on every change; `watch --json` prints the same as a stream. `pane.json` in the base
directory names the tab last open in the pane (`{"session": "s2"}`), also after it closes.

## Limits

- **Not a sandbox.** Apps run as you, with your files, network, CPU and GPU. Claims and the
  history are advisory: any program running as you can get past them.
- Commands run one at a time per session. They fail when the desktop is paused or
  unhealthy; nothing ever falls back to your own mouse or keyboard.
- `ok` means the window manager or input server took the request, not that the app finished.
  Check the screen, the app's state or the saved file.
- Apps that allow one instance per profile need a separate profile to run here as well.

## Troubleshooting

| Problem | Do |
| --- | --- |
| `agent desktop is stopped` | `agent-desk start` |
| `build the private WayVNC compatibility binary first` | `python3 scripts/build-wayvnc.py` |
| `agent input is paused` | You have control, or paused it: `agent-desk resume` |
| `agent desktop is claimed by …` | Wait, or use another session: `agent-desk -s NAME start` |
| `river, the compositor, crashed: reached unreachable code` | river 0.5.2 ends when a window closes before it was first drawn. `scripts/build-river.sh` builds one for the sessions that doesn't. For your own desktop, copy [the patch](patches/river/focus-of-unmapped-window.patch) to `/etc/portage/patches/gui-wm/river/` and rebuild river |
| `agent desktop is unhealthy: …` | It says which part ended and why. `agent-desk stop`, then `start`. A WayVNC that ends is replaced up to three times |
| `its supervisor was killed` | `agent-desk stop` or `start` ends what it left running |
| `start` fails | `supervisor.log` and `error.json` in the runtime directory |
| An app doesn't open | `agent-desk logs` |
| `controls` lists nothing in a Qt app | Gentoo builds Qt without it: USE `accessibility` for `dev-qt/qtbase` |
| Something is missing or odd | `agent-desk doctor` |
