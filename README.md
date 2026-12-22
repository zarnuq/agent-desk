# agent-desk

`agent-desk-pane` is a persistent window onto an [agent-desk](https://github.com/zarnuq/dotfiles/blob/main/de/.local/share/agent-desk/README.md)
desktop: the private headless river/Reach session an AI agent drives for GUI work.

- Live view of the desktop through its own RFB client on the private WayVNC Unix
  socket (`view.vnc`, no auth, Raw encoding).
- Status line: idle, working, stopped, or you have control.
- **Take over** / **Hand back**, **Stop agent** / **Resume agent**, and an on/off switch
  (`agent-desk start` / `stop`).
- **History**: what the agent did and what you did, from the supervisor's `activity.jsonl`.
- **Logs**: the tail of any `*.log` in the runtime directory.

The pane stays open across take-over, hand-back and desktop restarts, and reconnects
on its own. It sends input only while the supervisor reports manual control. One
pane runs per runtime directory (`pane.lock`).

## Build

```sh
cargo build --release
install -m755 target/release/agent-desk-pane ~/.local/bin/
```

With grabbit:

```yaml
github:
  agent-desk: { src: zarnuq/agent-desk, ref: main, bin: [agent-desk-pane], build: "cargo build --release --locked && cp target/release/agent-desk-pane $OUT/" }
```

## Environment

| Variable | Default |
| --- | --- |
| `AGENT_DESK_RUNTIME` | `$XDG_RUNTIME_DIR/agent-desk` |
| `AGENT_DESK_COMMAND` | `~/.local/bin/agent-desk` |
| `AGENT_DESK_PANE_DEBUG` | unset; set it to print input events to stderr |

## Input notes

ASCII goes as keysyms over RFB. Other text (é, λ) goes through `wtype` on the private
display, because WayVNC drops keysyms outside its US keymap. Ctrl/Alt chords are
level-matched: Ctrl+Shift+z sends `Z`, Ctrl+Shift+1 sends `!` and Shift+Tab sends
`ISO_Left_Tab`. A key's release sends the keysym its press sent. Super chords stay
with the host compositor.
