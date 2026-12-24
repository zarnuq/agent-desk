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
- **Signing in:** Google and Cloudflare refuse automated browsers. `signin URL` restarts the
  browser without automation, asks you to sign in under Take over, then restarts it.
- **Chromium:** `start --binary chromium` uses it instead of Firefox, with the same commands.
  The choice lasts until that browser ends; the next plain `start` is Firefox again.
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

## Using controls

- **Numbers** stay with their control and are never reused for another.
- **`fill`** checks every field before typing any, so a bad value leaves the form untouched.
  Each field is read back; one that a mask rewrote is a `MISMATCH` and exit 1. It never
  submits: `press` the button. `--json FILE|-` takes the fields as JSON.
- **`upload`** sets files on a file input, or on the button or label that belongs to it.
- **`hover`** reports what appeared. It lasts until the next pointer action.
- **`drag`** works for sliders, sortables and HTML5 drag and drop.
- **`download`** saves to `~/Downloads/agent-desk`, under a new name if one is taken.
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
| Uploading from outside `/tmp`, `~/Downloads/agent-desk` or a working directory in your home, or any path with a dot component (`.ssh`, `.env`) | `--confirmed` |
| `storage clear` | `--confirmed` |

`js` bypasses all of them. Use it only for setup and assertions.

## Checking a page

| Command | Finds | Exit 1 when |
| --- | --- | --- |
| `console` | Page errors, unhandled rejections, failed loads, `console.error` and `warn` | |
| `net` | `fetch` and `XMLHttpRequest` calls: method, status, time, path, size | |
| `links --check` | Dead links, images, scripts, frames and `#fragments` | any is dead |
| `perf` | Load timings, layout shift, weight and the slowest files | |
| `a11y` | Missing names, labels and `alt`, low contrast, skipped headings, bad ids and tabindex | any finding |
| `responsive DIR` | A screenshot per width, and what makes the page scroll sideways | any width overflows |
| `report DIR` | All evidence for one page in a folder, with a PASS/FAIL `report.md` | errors or dead links |

- **`console` and `net`** record from before a page's own scripts run, through a small extension
  in the agent's browser profile. When a page was not recorded from the start (one that was
  already open), they say so, and `reload` fixes it. Reading clears both unless you add `--keep`.
- **`net`** shows query strings as `?…` and never keeps request bodies; a token in the path
  still shows. `--body` adds the first 300 characters of each failed response, which stay in
  the site's `sessionStorage` until read. Page loads, images and `sendBeacon` aren't listed.
  `ERR` is a network error; `aborted` (by the page) and `redirect` don't count as failed.
- **`links --check`** contacts other sites only with `--external`. 401, 403 and 429 count as
  refused, not dead.
- **`a11y`** counts text over an image or gradient as not judged. `--tab N` also presses Tab
  N times and flags stops with no focus ring, hidden stops and traps. The page's own key
  handlers see those presses.
- **`responsive`** ignores content in its own scroller and `position: fixed` elements, and
  restores the viewport afterwards.
- **`report`** refuses a folder that isn't empty without `--force`. Failed requests are listed
  but don't change the verdict. It keeps the console buffer, and counts only this page's errors.

**Screenshots.** `shot` saves the page, `--full` all of it, `--control` or `--sel` one element.
An element larger than the viewport is cropped, and the output says so.

**Viewport.** `viewport 390x844` sizes the page in CSS pixels. It doesn't emulate touch or
pixel density. Chromium stops at 500 px wide, so use Firefox for phones. The window stays
floating after `viewport reset`.

**Storage.** `storage` lists the names, never the values, of this site's cookies,
localStorage, sessionStorage and IndexedDB. `storage clear --confirmed` empties them and signs
you out; name `--cookies`, `--local`, `--session` or `--idb` to clear only some. A database
the page holds open must be cleared from another page of the site. Other domains' cookies and
service workers are untouched.

## Settings

| Variable | Meaning |
| --- | --- |
| `AGENT_DESK_BROWSER_PORT` (or `--port`) | Control port; default 2899 for `main`, a free one for other sessions. `start` refuses a port in use |
| `AGENT_DESK_CHROMEDRIVER` | chromedriver to use, else `PATH`, else grabbit's |
| `AGENT_DESK_SECRET_FIELDS=allow` | Allow typing into secret fields |

The session's history names what was pressed or filled, never the values typed.
