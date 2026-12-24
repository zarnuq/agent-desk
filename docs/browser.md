# Browser commands

`agent-desk browser` drives a normal browser window on the agent's desktop by page
content instead of pixels, so it also works while the window is covered. You can watch
or take over at any time. `agent-desk browser --help` has the full syntax; this page
says what the commands do that the syntax doesn't. How it works inside is in
[CLAUDE.md](../CLAUDE.md#browser).

```sh
agent-desk browser start
agent-desk browser open localhost:3000        # lists the page's controls, numbered
agent-desk browser fill Name=Ada Newsletter=on
agent-desk browser press Save                 # by name or number
agent-desk browser wait --text 'Saved'
agent-desk browser console                    # errors since the last read
agent-desk browser stop
```

Exit codes: 0 done, 1 failed or problems found, 2 bad arguments, 3 not found, stale,
ambiguous or timed out, 4 refused by a guard.

## Starting and signing in

- **Profile:** each session has its own, and it keeps its cookies. `browser stop` closes the
  browser cleanly; killing it can lose a sign-in.
- **As you:** `start --signed-in` begins with a copy of the sign-ins in your own Zen, Firefox or
  LibreWolf (the one used last, or `--binary`), which may stay open. It copies cookies and what
  sites keep, not saved passwords, cards, certificates, Sync, history or extensions. The copy is as of
  that start, in a profile of its own; the next `start --signed-in` takes a new one. Signing out in it
  ends the sign-in in yours as well, since they are the same one.
- **Signing in:** Google and Cloudflare refuse automated browsers. `signin URL` restarts the
  browser without automation, asks you to sign in under Take over, then restarts it.
- **Chromium:** `start --binary chromium` uses it instead of Firefox, with the same commands.
  The choice lasts until that browser ends; the next plain `start` is Firefox again.
- **Light and dark:** `start --scheme light` (or `dark`) sets what `prefers-color-scheme` says to
  pages. On a running browser it restarts it on the same page, signed in as before. Without it,
  pages see the desktop's own setting.
- **Extensions:** `start --binary chromium --extension DIR` loads an unpacked one (repeatable;
  a different set restarts the browser). `extensions` lists them with their pages.
  `chrome-extension://` pages can't be opened: test an extension by what it does on web pages.

## Going to a page

`open` reads an address like an address bar. A scheme is kept, and `/path` and `./path` are
files. `localhost[:port]`, single-label hosts (`router`), `.local`, `.lan`, `.home.arpa` and
private, link-local or CGNAT addresses get `http://`; everything else gets `https://`.

`wait` returns when all its conditions hold: `--text`, `--gone`, `--control`, `--url`, `--sel`.
On timeout (default 10 s, at most 300) it exits 3 with what is still missing. Use it after a
`press` that starts something, not `sleep`. A dialog that opens meanwhile also ends it.

A page that is still loading after a command says so. In Chromium what it has shown so far can be
used; Firefox takes the next command once the load is over (30 s at most, then an error), and
`agent-desk key Escape` stops it. Commands on one browser wait for each other, so a long `wait`
holds up the next.

- **Moving on:** `back`, `forward` and `reload` work as in any browser.
- **Tabs:** `tabs` numbers them from 0, with `*` at the one in use. `tab N` switches, `close [N]`
  closes one, but never the last. When a press opens a tab the answer gives its number, and
  commands stay where they were until `tab N`. `open --new-tab URL` opens one and goes there.
- **Frames:** commands see one frame at a time, at first the page itself. `frames` lists the iframes,
  `frame N` works inside one from then on (`N/M` for one inside another), and `frame top` goes back.
  If the frame goes away, the next answer says that you are back in the page.
- **Scrolling:** `scroll [down|up|top|bottom] [PAGES]` says how far it went, and whether the page
  loaded more. `--control N` scrolls the list that control is in, and `--to TEXT` brings that text
  into view.

## Using controls

- **Numbers** stay with their control and are never reused for another. When a page gives a
  control a new meaning (a long list that reuses its rows), the old number is refused once and
  the answer says what it is now. `frames` numbers frames the same way.
- **What a command did** follows it: where it led, controls that are new, changed or gone, text
  that came or went (a running clock is left out), where the focus went, and requests that are
  still open. `not submitted: …` means the browser itself held the form back.
- **Out of view:** listings show what is in view and count the rest. `controls --all` has all,
  marked `^` above, `v` below, `<` and `>` beside. Text and controls in shadow roots are
  included, closed ones too.
- **`fill`** checks every field before typing any, so a bad value leaves the form untouched.
  Each field is read back; one that a mask rewrote is a `MISMATCH` and exit 1. It never
  submits: `press` the button. `--json FILE|-` takes the fields as JSON.
- **`type`** goes into the field that has the focus. `--clear` replaces what it holds. Monaco, Ace and
  CodeMirror need `--editor`, which pastes, because they add brackets of their own to typed text.
- **`upload`** sets files on a file input, or on the button or label that belongs to it.
- **`hover`** reports what appeared. It lasts until the next pointer action.
- **`drag`** works for sliders, sortables and HTML5 drag and drop.
- **`download`** saves to `~/Downloads/agent-desk`, or the folder after `--to`, under a new name
  if one is taken. `--to` follows the same path rule as `upload`.
- **`key`** looks at the focused control before each key, so `key Tab Enter` meets the guards below.
- **Line breaks:** `--text -` drops the one that ends stdin. A field of one line refuses others,
  because there they press Enter.
- **Dialogs:** `dialog accept` or `dismiss` answers an alert, confirm or prompt (`--text` fills it).
- **Printing:** a page that asks to print gets no dialog; the command says that it asked.
- **`press`** also takes `--double` and `--right`. A field the browser itself rejects shows its
  message in the listing: `[invalid: Please enter an email address.]`.
- **`fill`** knows colours (`#ff8800`), dates and times (`2026-12-24`, `09:30`), ranges, and lists
  with several choices (`Toppings=Ham,Olives`), and refuses what the field can't hold.
- **`table`** lists the page's tables; `table 2` prints one as tab-separated rows, `--json` as
  arrays of cells. **`pdf PATH`** saves the page as a PDF.

### Guards

These exit 4 instead of acting:

| Refused | To allow it |
| --- | --- |
| Typing into a password or other secret field | `AGENT_DESK_SECRET_FIELDS=allow` |
| Pressing, or submitting with Enter, a control named like Delete or Pay; dropping on one; changing such a check box | `--confirmed` |
| `dialog accept` when its text is about deleting or paying | `--confirmed` |
| Uploading from, or `download --to`, a place outside `/tmp`, `~/Downloads/agent-desk` and a working directory in your home, or with a dot name below those (`.env`). A working directory that is itself a dot folder (`~/.ssh`) opens nothing | `--confirmed` |
| `storage clear` | `--confirmed` |

`js` bypasses all of them. Use it only for setup and assertions.

`pause`, Take over and another agent's claim also stop a command that is halfway, such as a long
`fill` or `a11y --tab 200`.

## Checking a page

| Command | Finds | Exit 1 when |
| --- | --- | --- |
| `console` | Page errors, unhandled rejections, failed loads, what a content security policy blocked, `console.error` and `warn` | |
| `net` | `fetch` and `XMLHttpRequest` calls: method, status, time, path, size | |
| `links --check` | Dead links, images, scripts, frames and `#fragments` | any is dead |
| `perf` | Load timings, layout shift, weight and the slowest files | |
| `a11y` | Missing names, labels and `alt`, low contrast, skipped headings, bad ids and tabindex | any finding |
| `responsive DIR` | A screenshot per width, and what makes the page scroll sideways | any width overflows or can't be measured |
| `report DIR` | All evidence for one page in a folder, with a PASS/FAIL `report.md` | errors or dead links |

- **`console` and `net`** record from before a page's own scripts run, through a small extension
  in the agent's browser profile. When a page was not recorded from the start (one that was
  already open), they say so, and `reload` fixes it. Reading clears both unless you add `--keep`.
- **`net`** shows query strings as `?…` and never keeps request bodies; a token in the path
  still shows. `--body` adds the first 300 characters of each failed response, which stay in
  the site's `sessionStorage` until read. Page loads, images and `sendBeacon` aren't listed.
  `ERR` is a network error; `aborted` (by the page) and `redirect` don't count as failed.
  `waiting` is one that has no answer yet.
- **`links --check`** contacts other sites only with `--external`. 401, 403 and 429 count as
  refused, not dead. A page that is gone stays dead when it sends people elsewhere, to the sign-in
  page for one. Links whose text or address says sign out, delete, remove or unsubscribe are listed
  but not asked for: on some sites asking is enough to do it.
- **`a11y`** counts text over an image or gradient as not judged. `--tab N` also presses Tab
  N times and flags stops with no focus ring, hidden stops and traps. The page's own key
  handlers see those presses.
- **`responsive`** ignores content in its own scroller and `position: fixed` elements, and
  restores the viewport afterwards.
- **`report`** refuses a folder that isn't empty without `--force`. Failed requests are listed
  but don't change the verdict. It counts this page's errors since it was last loaded, those
  `console` has already shown included.

**Screenshots.** `shot` saves the page, `--full` all of it, `--control` or `--sel` one element.
An element larger than the viewport is cropped, and the output says so.

**Viewport.** `viewport 390x844` sizes the page in CSS pixels. It doesn't emulate touch or
pixel density. Chromium's windows stop at 500 px wide; below that it lays out only the current tab
that narrow, inside the same window. The window stays floating after `viewport reset`.

**Storage.** `storage` lists the names, never the values, of this site's cookies,
localStorage, sessionStorage and IndexedDB. `storage clear --confirmed` empties them and signs
you out; name `--cookies`, `--local`, `--session` or `--idb` to clear only some. A database
the page holds open must be cleared from another page of the site. Other domains' cookies and
service workers are untouched.

## Settings

| Variable | Meaning |
| --- | --- |
| `AGENT_DESK_BROWSER_PORT` (or `--port`) | Control port for `start`; default 2899 for `main`, a free one for other sessions. `start` refuses a port in use. The other commands use the port their session's browser was started with; `--port` names another |
| `AGENT_DESK_CHROMEDRIVER` | chromedriver to use, else `PATH`, else grabbit's |
| `AGENT_DESK_SECRET_FIELDS=allow` | Allow typing into secret fields, and print keys, tokens and (with `--signed-in`) cookie values instead of `[hidden …]` |

The session's history names what was pressed or filled, never the values typed.
