"""agent-desk browser: work web pages in a Firefox on the agent desktop, through
Marionette (DOM level: no OCR, no pixel coordinates).

The window is an ordinary GUI Firefox on the private desktop, so the user can
watch it (View) or take it over (Take control) at any time. Every command opens
a Marionette session and closes it again; nothing stays attached between calls.

Adapted from an earlier personal Marionette script (the Marionette client, shadow-DOM walking,
tabs and frames, settling SPAs) and from Omarchy's `agent browser` (stable
control numbers, a report of what changed after every action, fields read back
after filling, guards for secrets and destructive buttons).

Exit status: 0 done, 1 failed, 2 bad arguments, 3 not found / stale / ambiguous,
4 refused by a guard (secret field, paste, destructive control without
--confirmed).
"""
import base64
import concurrent.futures
import contextlib
import fcntl
import hashlib
import json
import os
import re
import shutil
import socket
import struct
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ELEM = 'element-6066-11e4-a52e-4f735466cecf'
DEFAULT_PORT = 2899  # certs workers use 2828+N on the same desktop
STATE_HOME = Path(os.environ.get('XDG_STATE_HOME', str(Path.home() / '.local/state'))) / 'agent-desk'
DOWNLOADS = Path.home() / 'Downloads' / 'agent-desk'
# Names and autocomplete tokens of fields that take secrets. Checked in the page too.
SECRET_RE = (r'(^|[^a-z0-9])(pass(word|code|phrase)?|pwd|pin|otp|one ?time|2fa|totp|cvv|cvc|csc|card ?(number|no)|'
             r'cc ?(num|csc|exp)|ssn|security ?code)([^a-z0-9]|$)')  # on words: camelCase and _-. split first
# A press on one of these needs --confirmed: it can lose data or spend money.
DESTRUCTIVE_RE = re.compile(r'\b(delete|remove|erase|purge|destroy|wipe|discard|permanently|empty trash|'
                            r'close account|deactivate|unsubscribe|cancel (subscription|plan|order)|'
                            r'trash|recycle bin|pay|purchase|buy|place order|checkout|confirm order|transfer|send money)\b', re.I)
KEYS = {'enter': '\ue007', 'return': '\ue006', 'tab': '\ue004', 'escape': '\ue00c', 'esc': '\ue00c',
        'backspace': '\ue003', 'delete': '\ue017', 'insert': '\ue016', 'space': ' ',
        'up': '\ue013', 'down': '\ue015', 'left': '\ue012', 'right': '\ue014',
        'pageup': '\ue00e', 'pagedown': '\ue00f', 'home': '\ue011', 'end': '\ue010',
        'ctrl': '\ue009', 'control': '\ue009', 'shift': '\ue008', 'alt': '\ue00a',
        'meta': '\ue03d', 'super': '\ue03d',
        **{f'f{i}': chr(0xe030 + i) for i in range(1, 13)}}
CTRL, META, SHIFT, INSERT, END = KEYS['ctrl'], KEYS['meta'], KEYS['shift'], KEYS['insert'], KEYS['end']
# ElementSendKeys reads these as key codes: Ctrl+V or Enter hidden inside "text".
PRIVATE_USE = re.compile('[\ue000-\uf8ff]')


# Firefox's toolbars hold the window at 500 px or wider; phone viewports need less.
MIN_WIDTH_CSS = """/* agent-desk: lets `browser viewport` go below 500 px (rewritten on start) */
:root, #navigator-toolbox, #nav-bar, #nav-bar-customization-target, #TabsToolbar, #urlbar-container, #urlbar,
#search-container { min-width: 0 !important; }
"""


class Usage(Exception):
    code = 2


class Stale(Exception):
    code = 3


class Refused(Exception):
    code = 4


class Marionette:
    """The Marionette wire protocol: length-prefixed JSON over TCP."""

    def __init__(self, port):
        self.sock = socket.create_connection(('127.0.0.1', port), timeout=60)
        self.buf = b''
        self.msg_id = 0
        self._read()  # handshake

    def _read(self):
        while b':' not in self.buf:
            self.buf += self._recv()
        size, rest = self.buf.split(b':', 1)
        size = int(size)
        while len(rest) < size:
            rest += self._recv()
        self.buf = rest[size:]
        return json.loads(rest[:size])

    def _recv(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise RuntimeError('Marionette closed the connection')
        return chunk

    def cmd(self, name, params=None):
        self.msg_id += 1
        data = json.dumps([0, self.msg_id, name, params or {}]).encode()
        self.sock.sendall(str(len(data)).encode() + b':' + data)
        while True:
            reply = self._read()
            if reply[0] == 1 and reply[1] == self.msg_id:
                break
        if reply[2]:
            err = reply[2]
            raise RuntimeError(f"{err.get('error')}: {err.get('message', '')[:300]}")
        result = reply[3]
        return result.get('value', result) if isinstance(result, dict) else result

    def js(self, script, *args):
        return self.cmd('WebDriver:ExecuteScript', {'script': script, 'args': list(args)})

    def close(self):
        try:
            self.cmd('WebDriver:DeleteSession')
        except (OSError, RuntimeError):
            pass
        self.sock.close()


def engine_of(binary):
    """'chromium' for Chromium-family binaries, else 'firefox' (Firefox, Zen, LibreWolf…)."""
    name = Path(binary or 'firefox').name.lower()
    return 'chromium' if any(k in name for k in ('chromium', 'chrome', 'brave', 'vivaldi', 'edge')) else 'firefox'


def unpacked_id(path):
    """The id Chromium gives an unpacked extension: SHA-256 of its absolute
    path, first 32 hex digits spelled with a-p."""
    digest = hashlib.sha256(str(Path(path).expanduser().absolute()).encode()).hexdigest()[:32]
    return ''.join(chr(ord('a') + int(c, 16)) for c in digest)


class ChromeDriver:
    """The Marionette client's interface (`cmd`, `js`, `close`) over a
    chromedriver attached to an already running Chromium (its DevTools port),
    so every verb runs unchanged. chromedriver lives for one CLI call;
    deleting an attached session leaves the browser running."""

    # Marionette command -> (HTTP method, path under the session; {id} from params)
    ROUTES = {
        'WebDriver:Navigate': ('POST', '/url'), 'WebDriver:GetCurrentURL': ('GET', '/url'),
        'WebDriver:GetTitle': ('GET', '/title'), 'WebDriver:ExecuteScript': ('POST', '/execute/sync'),
        'WebDriver:GetWindowHandle': ('GET', '/window'), 'WebDriver:GetWindowHandles': ('GET', '/window/handles'),
        'WebDriver:SwitchToWindow': ('POST', '/window'), 'WebDriver:NewWindow': ('POST', '/window/new'),
        'WebDriver:CloseWindow': ('DELETE', '/window'), 'WebDriver:PerformActions': ('POST', '/actions'),
        'WebDriver:ReleaseActions': ('DELETE', '/actions'), 'WebDriver:GetCookies': ('GET', '/cookie'),
        'WebDriver:DeleteAllCookies': ('DELETE', '/cookie'), 'WebDriver:GetAlertText': ('GET', '/alert/text'),
        'WebDriver:AcceptAlert': ('POST', '/alert/accept'), 'WebDriver:DismissAlert': ('POST', '/alert/dismiss'),
        'WebDriver:SendAlertText': ('POST', '/alert/text'), 'WebDriver:SetTimeouts': ('POST', '/timeouts'),
        'WebDriver:ElementClick': ('POST', '/element/{id}/click'),
        'WebDriver:ElementClear': ('POST', '/element/{id}/clear'),
        'WebDriver:ElementSendKeys': ('POST', '/element/{id}/value'),
    }

    def __init__(self, debug_port, driver_port, session=None):
        """Attach to the chromedriver `browser start` launched. One session
        lives as long as the browser, so a dialog a page opened between two
        commands is known to the next (a fresh session would hang on it)."""
        self.debug_port, self.port, self.session = debug_port, driver_port, session
        try:
            ready = self._http('GET', '/status', None).get('ready')
        except (OSError, RuntimeError):
            ready = False
        if not ready:
            raise RuntimeError('chromedriver is not answering; `browser stop` and `browser start --binary chromium`')

    def _http(self, method, path, body):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(f'http://127.0.0.1:{self.port}{path}', data=data, method=method,
                                     headers={'Content-Type': 'application/json'})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                reply = json.loads(r.read() or b'{}')
        except urllib.error.HTTPError as e:
            try:
                reply = json.loads(e.read() or b'{}')
            except ValueError:
                raise RuntimeError(f'chromedriver HTTP {e.code}') from None
        value = reply.get('value')
        if isinstance(value, dict) and value.get('error'):
            raise RuntimeError(f"{value['error']}: {str(value.get('message', ''))[:300]}")
        return value

    def cdp(self, method, params=None):
        """A DevTools command through chromedriver (full-page shots, downloads)."""
        return self._http('POST', f'/session/{self.session}/goog/cdp/execute', {'cmd': method, 'params': params or {}})

    def cmd(self, name, params=None):
        params = dict(params or {})
        if name == 'WebDriver:NewSession' and self.session:
            try:
                self._http('GET', f'/session/{self.session}/window/handles', None)
                return {'sessionId': self.session}  # still attached: reuse it
            except (OSError, RuntimeError):
                self.session = None
        if name == 'WebDriver:NewSession':
            # chromedriver lists no chrome-extension:// tab and can't attach when
            # those are all there is: keep one ordinary tab around.
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{self.debug_port}/json/list', timeout=5) as r:
                    pages = [t for t in json.loads(r.read()) if t.get('type') == 'page'
                             and not t.get('url', '').startswith('chrome-extension://')]
                if not pages:
                    urllib.request.urlopen(urllib.request.Request(
                        f'http://127.0.0.1:{self.debug_port}/json/new?about:blank', method='PUT'), timeout=5).close()
            except (OSError, ValueError):
                pass
            caps = {'browserName': 'chrome', 'goog:chromeOptions': {'debuggerAddress': f'127.0.0.1:{self.debug_port}'},
                    'pageLoadStrategy': params.get('pageLoadStrategy', 'eager'),
                    'unhandledPromptBehavior': params.get('unhandledPromptBehavior', 'ignore')}
            got = self._http('POST', '/session', {'capabilities': {'alwaysMatch': caps}})
            self.session = got['sessionId']
            return got
        if name == 'WebDriver:DeleteSession':
            if self.session:
                self._http('DELETE', f'/session/{self.session}', None)
                self.session = None
            return None
        if name == 'Marionette:SetContext':
            return None  # chromedriver is always in content
        if name == 'WebDriver:SwitchToFrame':
            frame = {ELEM: params['element']} if params.get('element') else params.get('id')
            return self._http('POST', f'/session/{self.session}/frame', {'id': frame})
        if name == 'WebDriver:TakeScreenshot':
            if params.get('id'):
                return self._http('GET', f"/session/{self.session}/element/{params['id']}/screenshot", None)
            if params.get('full'):
                size = self.cdp('Page.getLayoutMetrics')['cssContentSize']
                return self.cdp('Page.captureScreenshot', {
                    'format': 'png', 'captureBeyondViewport': True,
                    'clip': {'x': 0, 'y': 0, 'width': size['width'], 'height': size['height'], 'scale': 1}})['data']
            return self._http('GET', f'/session/{self.session}/screenshot', None)
        if name not in self.ROUTES:
            raise RuntimeError(f'unsupported operation: {name} is not available in Chromium')
        method, path = self.ROUTES[name]
        path = path.format(id=params.pop('id', ''))
        if name == 'WebDriver:ElementSendKeys':
            params = {'text': params.get('text', '')}
        return self._http(method, f'/session/{self.session}{path}', params if method == 'POST' else None)

    def js(self, script, *args):
        return self.cmd('WebDriver:ExecuteScript', {'script': script, 'args': list(args)})

    def close(self):
        pass  # the session outlives the call (see __init__); `browser stop` ends it with the driver


# Pages built from web components keep their content in open shadow roots,
# which querySelectorAll and innerText don't see (netacad).
DEEP = r"""
const deepAll = (sel) => {
  const out = [];
  const visit = (root) => {
    for (const e of root.querySelectorAll('*')) {
      if (e.matches(sel)) out.push(e);
      if (e.shadowRoot) visit(e.shadowRoot);
    }
  };
  visit(document);
  return out;
};
const byRef = (n) => deepAll(`[data-agent-ref="${n}"]`)[0] || null;
"""

# Accessible-ish role and name, secret fields, the focused element. One copy,
# shared by the listing and by the type/key guards.
NAMES = r"""
const SECRET_SRC = %s;
""" % json.dumps(SECRET_RE) + r"""
const squeeze = (s) => (s || '').replace(/\s+/g, ' ').trim();
const roleOf = (e) => {
  const r = (e.getAttribute('role') || '').split(' ')[0];
  if (r) return {checkbox: 'check box', radio: 'radio button', menuitem: 'menu item', combobox: 'combo box',
                 textbox: 'entry', searchbox: 'entry', spinbutton: 'spin button', option: 'list item',
                 tab: 'page tab'}[r] || r;
  const t = e.tagName;
  if (t === 'A') return 'link';
  if (t === 'BUTTON' || t === 'SUMMARY') return 'button';
  if (t === 'SELECT') return e.multiple ? 'list box' : 'combo box';
  if (t === 'TEXTAREA' || e.isContentEditable) return 'entry';
  if (t === 'INPUT') return {checkbox: 'check box', radio: 'radio button', range: 'slider', number: 'spin button',
    submit: 'button', button: 'button', reset: 'button', image: 'button', file: 'file chooser',
    password: 'password text'}[e.type] || 'entry';
  return 'clickable';
};
const nameOf = (e) => {
  const by = e.getAttribute('aria-labelledby');
  if (by) { const t = squeeze(by.split(/\s+/).map(id => (document.getElementById(id) || {}).innerText || '').join(' ')); if (t) return t; }
  const aria = squeeze(e.getAttribute('aria-label')); if (aria) return aria;
  if (e.labels && e.labels.length) { const t = squeeze([...e.labels].map(l => l.innerText).join(' ')); if (t) return t; }
  if (e.tagName === 'INPUT' && /^(submit|button|reset)$/.test(e.type)) return squeeze(e.value);
  if (!/^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName) && !e.isContentEditable) { const t = squeeze(e.innerText); if (t) return t; }
  const img = e.querySelector && e.querySelector('img[alt]'); if (img && squeeze(img.alt)) return squeeze(img.alt);
  return squeeze(e.title || e.placeholder || e.getAttribute('name') || '');
};
const secretRe = new RegExp(SECRET_SRC, 'i');
const words = (t) => (t || '').replace(/([a-z])([A-Z])/g, '$1 $2').replace(/[_.\-]/g, ' ');
// Fields only: a link named "Forgot password?" is not a secret field.
const isSecret = (e) => (/^(INPUT|TEXTAREA)$/.test(e.tagName) || e.isContentEditable) && (e.type === 'password'
  || /cc-|password|one-time-code/.test(e.getAttribute('autocomplete') || '')
  || secretRe.test(words([e.getAttribute('name'), e.id, e.getAttribute('aria-label'), e.placeholder, nameOf(e)].join(' '))));
const focused = () => { let a = document.activeElement;
  while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
  return a && a !== document.body && a !== document.documentElement ? a : null; };
"""

# Every visible control in the current frame, numbered. A control keeps its
# number while it stays in the DOM; a new one takes the next number from a
# counter that only grows (kept by the caller across pages), so a number never
# comes to mean a different control.
SNAPSHOT_JS = DEEP + NAMES + r"""
// Numbers already on the page win over the saved counter (a command killed after
// stamping never saved it), and a stamp a page cloned onto a copy is dropped, so
// two elements never share a number.
const stamped = deepAll('[data-agent-ref]');
let next = Math.max(arguments[0], 1 + stamped.reduce((m, e) => Math.max(m, +e.getAttribute('data-agent-ref') || 0), 0));
const seen = new Set();
for (const e of stamped) { const n = e.getAttribute('data-agent-ref'); if (seen.has(n)) e.removeAttribute('data-agent-ref'); else seen.add(n); }
const SEL = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable=""],[contenteditable=true],'
  + '[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],'
  + '[role=menuitemcheckbox],[role=menuitemradio],[role=option],[role=combobox],[role=textbox],'
  + '[role=searchbox],[role=slider],[role=spinbutton],[onclick]';
const out = [];
for (const e of deepAll(SEL)) {
  let r = e.getBoundingClientRect(), st = getComputedStyle(e);
  const unseen = () => r.width < 2 || r.height < 2 || st.visibility === 'hidden' || st.display === 'none';
  if (unseen() && /^(checkbox|radio)$/.test(e.type) && e.labels && e.labels.length) {  // drawn by its label
    r = e.labels[0].getBoundingClientRect(); st = getComputedStyle(e.labels[0]);
  }
  if (unseen() || e.closest('[aria-hidden=true]')) continue;
  let n = e.getAttribute('data-agent-ref');
  if (n === null) { n = String(next++); e.setAttribute('data-agent-ref', n); }
  const role = roleOf(e);
  const secret = isSecret(e);
  let value = '';
  if (e.tagName === 'SELECT') value = squeeze([...e.selectedOptions].map(o => o.text).join(', '));
  else if (e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && /entry|spin|slider|password/.test(role))) value = e.value;
  else if (e.isContentEditable) value = squeeze(e.innerText);
  if (secret && value) value = '••••';
  const states = [];
  if (e.checked || e.getAttribute('aria-checked') === 'true') states.push('checked');
  if (e.disabled || e.getAttribute('aria-disabled') === 'true') states.push('disabled');
  if (e.getAttribute('aria-expanded') === 'true') states.push('expanded');
  if (e.getAttribute('aria-selected') === 'true' || e.getAttribute('aria-pressed') === 'true') states.push('selected');
  if (e.readOnly) states.push('read-only');
  if (secret) states.push('secret');
  const row = e.parentElement && e.parentElement.closest('tr,[role=row],li,[role=listitem],article,fieldset');
  out.push({n: +n, role, name: nameOf(e).slice(0, 100), value: String(value).slice(0, 80), states,
            view: r.bottom < 0 ? 'above' : r.top > innerHeight ? 'below' : 'in',
            row: row ? squeeze(row.innerText).split(' ').slice(0, 6).join(' ').slice(0, 40) : ''});
  if (out.length >= 600) break;
}
return {items: out, next};
"""

# A static accessibility audit of the current frame (or one subtree): the
# checks that need no assistive technology to judge. Contrast composites the
# text's background up the ancestors; text over an image or gradient can't be
# judged and is counted as unknown.
A11Y_JS = DEEP + NAMES + r"""
const [contrast, sel, cap] = arguments;
const scope = sel ? deepAll(sel)[0] : document;
if (!scope) return {error: 'no element matches ' + sel};
const all = (q) => sel ? [scope, ...scope.querySelectorAll('*')].filter(e => e.matches(q)) : deepAll(q);
const out = [];
const shown = (e) => { const r = e.getBoundingClientRect(), st = getComputedStyle(e);
  return r.width >= 1 && r.height >= 1 && st.visibility !== 'hidden' && st.display !== 'none'; };
const label = (e) => {
  let n = e.tagName.toLowerCase();
  if (e.id) n += '#' + e.id; else if (e.classList.length) n += '.' + [...e.classList].slice(0, 2).join('.');
  const name = squeeze(nameOf(e)).slice(0, 40);
  return name ? n + " '" + name + "'" : n;
};
const add = (rule, e, detail) => { if (out.length < cap) out.push({rule, where: e ? label(e) : 'page', detail: detail || ''}); };
const hiddenTree = (e) => !!e.closest('[aria-hidden=true]');

if (!sel) {
  if (!squeeze(document.documentElement.getAttribute('lang'))) add('lang', null, '<html> has no lang');
  if (!squeeze(document.title)) add('title', null, 'empty <title>');
}
// Controls with no accessible name (form fields are the label rule's).
const CONTROLS = 'a[href],button,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],'
  + '[role=tab],[role=menuitem],[role=option],[role=combobox],[role=slider]';
const FIELDS = 'input:not([type=hidden]):not([type=submit]):not([type=button]):not([type=reset]):not([type=image]),select,textarea';
const realName = (e) => {
  const n = nameOf(e);
  // nameOf falls back to the name attribute, which no screen reader reads out
  return n && n !== squeeze(e.getAttribute('name')) ? n : '';
};
for (const e of all(CONTROLS)) {
  if (e.matches(FIELDS) || !shown(e) || hiddenTree(e)) continue;
  if (!realName(e)) add('no-name', e, 'a ' + roleOf(e) + ' with no accessible name (text, aria-label or alt)');
}
for (const e of all(FIELDS)) {
  if (!shown(e) || hiddenTree(e)) continue;
  const labelled = (e.labels && e.labels.length && squeeze([...e.labels].map(l => l.innerText).join(' ')))
    || squeeze(e.getAttribute('aria-label')) || e.getAttribute('aria-labelledby') || squeeze(e.title);
  if (!labelled) add('label', e, e.placeholder ? 'placeholder only, no label' : 'no label');
}
for (const e of all('img,svg[role=img],[role=img]')) {
  if (!shown(e) || hiddenTree(e)) continue;
  if (e.tagName === 'IMG' ? !e.hasAttribute('alt') && !squeeze(e.getAttribute('aria-label'))
      : !squeeze(e.getAttribute('aria-label')) && !e.getAttribute('aria-labelledby') && !(e.querySelector && e.querySelector('title')))
    add('img-alt', e, e.tagName === 'IMG' ? 'no alt (alt="" if decorative)' : 'image role with no name');
}
// Headings that skip a level going down (h2 -> h4).
let last = 0;
for (const h of all('h1,h2,h3,h4,h5,h6,[role=heading]')) {
  if (!shown(h) || hiddenTree(h)) continue;
  const lv = h.tagName[0] === 'H' && h.tagName.length === 2 ? +h.tagName[1] : +(h.getAttribute('aria-level') || 2);
  if (last && lv > last + 1) add('heading-skip', h, 'h' + last + ' then h' + lv);
  last = lv;
}
const ids = {};
for (const e of all('[id]')) ids[e.id] = (ids[e.id] || 0) + 1;
const refs = new Set();
for (const e of all('[for],[aria-labelledby],[aria-describedby],[aria-controls]'))
  for (const a of ['for', 'aria-labelledby', 'aria-describedby', 'aria-controls'])
    for (const id of (e.getAttribute(a) || '').split(/\s+/)) if (id) refs.add(id);
for (const id of refs) if (ids[id] > 1) add('dup-id', document.getElementById(id), 'id "' + id + '" is used ' + ids[id] + ' times and referenced by a label or ARIA');
for (const e of all('[tabindex]')) if (+e.getAttribute('tabindex') > 0) add('tabindex', e, 'tabindex=' + e.getAttribute('tabindex') + ' reorders the Tab key');
const FOCUSABLE = 'a[href],button,input:not([type=hidden]),select,textarea,[tabindex]:not([tabindex="-1"]),[contenteditable=true]';
for (const e of all('[aria-hidden=true] ' + FOCUSABLE.split(',').join(',[aria-hidden=true] ')))
  if (!e.disabled && shown(e)) add('hidden-focusable', e, 'focusable inside aria-hidden: reachable by Tab, silent to a screen reader');

let unknown = 0;
if (contrast) {
  const rgba = (c) => { const m = /^rgba?\(([\d.]+),\s*([\d.]+),\s*([\d.]+)(?:,\s*([\d.]+))?\)$/.exec(c || '');
    return m ? [+m[1], +m[2], +m[3], m[4] === undefined ? 1 : +m[4]] : null; };
  const over = (top, under) => { const a = top[3]; return [0, 1, 2].map(i => top[i] * a + under[i] * (1 - a)).concat(1); };
  const lum = (c) => { const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]); };
  const background = (e) => {
    const layers = [];
    for (let a = e; a; a = a.parentElement || (a.getRootNode && a.getRootNode().host) || null) {
      const st = getComputedStyle(a);
      if (st.backgroundImage && st.backgroundImage !== 'none') return null;
      const c = rgba(st.backgroundColor);
      if (c === null) return null;
      if (c[3] > 0) { layers.push(c); if (c[3] >= 1) break; }
    }
    return layers.reduceRight((under, top) => over(top, under), [255, 255, 255, 1]);
  };
  let n = 0;
  for (const e of all('body *')) {
    if (++n > 3000) break;
    if (![...e.childNodes].some(t => t.nodeType === 3 && t.textContent.trim())) continue;
    if (!shown(e) || hiddenTree(e) || e.closest('[disabled],[aria-disabled=true]')) continue;
    const st = getComputedStyle(e);
    const fg0 = rgba(st.color), bg = background(e);
    if (!fg0 || !bg) { unknown++; continue; }
    const fg = over(fg0, bg);
    const [hi, lo] = [lum(fg), lum(bg)].sort((x, y) => y - x);
    const ratio = (hi + 0.05) / (lo + 0.05);
    const px = parseFloat(st.fontSize), large = px >= 24 || (px >= 18.66 && +st.fontWeight >= 700);
    if (ratio < (large ? 3 : 4.5))
      add('contrast', e, ratio.toFixed(2) + ':1, needs ' + (large ? '3' : '4.5') + ':1 (' + st.color + ' on rgb(' + bg.slice(0, 3).map(Math.round).join(', ') + '))');
  }
}
return {findings: out, unknown, full: out.length >= cap};
"""

# The element focus is on, for the Tab walk: what it is and whether focus is
# drawn (an outline or a box-shadow; a page that marks focus some other way
# reads as not drawn).
FOCUS_JS = DEEP + NAMES + r"""
const e = focused();
if (!e) return null;
const r = e.getBoundingClientRect(), st = getComputedStyle(e);
const ring = (st.outlineStyle !== 'none' && parseFloat(st.outlineWidth) > 0) || (st.boxShadow && st.boxShadow !== 'none');
let id = e.getAttribute('data-agent-focus');
if (!id) { id = String(Math.random()).slice(2, 10); e.setAttribute('data-agent-focus', id); }
return {id, role: roleOf(e), name: nameOf(e).slice(0, 60), ring: !!ring,
        shown: r.width >= 1 && r.height >= 1 && st.visibility !== 'hidden' && !e.closest('[aria-hidden=true]'),
        tag: e.tagName.toLowerCase()};
"""

TEXT_JS = r"""
let t = document.body ? document.body.innerText : '';
if (t.trim().length < 200 && [...document.querySelectorAll('*')].some(e => e.shadowRoot)) {
  const txt = (n) => {
    if (n.nodeType === 3) return n.data;
    if (n.nodeType !== 1 && n.nodeType !== 11) return '';
    if (n.nodeType === 1) {
      if (/^(SCRIPT|STYLE|TEMPLATE|NOSCRIPT)$/.test(n.tagName)) return '';
      const st = getComputedStyle(n);
      if (st.display === 'none' || st.visibility === 'hidden') return '';
      if (n.tagName === 'SLOT') return n.assignedNodes().map(txt).join('');
      const inner = n.shadowRoot ? txt(n.shadowRoot) : [...n.childNodes].map(txt).join('');
      return /^(inline|contents)/.test(st.display) ? inner : '\n' + inner + '\n';
    }
    return [...n.childNodes].map(txt).join('');
  };
  t = txt(document.body);
}
return t.replace(/[ \t]+/g, ' ').replace(/\n\s*\n+/g, '\n').trim();
"""

# Every link-like reference in the page (shadow roots too), absolute, with a
# missing in-page #fragment found here rather than over the network.
LINKS_JS = DEEP + r"""
const out = [], seen = new Set();
const add = (kind, url, text, e) => {
  if (!url) return;
  let u; try { u = new URL(url, document.baseURI); } catch (err) { out.push({kind, url, text, bad: 'malformed'}); return; }
  if (seen.has(kind + u.href)) return;
  seen.add(kind + u.href);
  let bad = null;
  const here = new URL(location.href); here.hash = ''; const there = new URL(u.href); there.hash = '';
  if (kind === 'link' && u.hash.length > 1 && there.href === here.href) {
    const id = decodeURIComponent(u.hash.slice(1));
    if (!document.getElementById(id) && !document.getElementsByName(id).length) bad = 'missing #' + id;
  }
  out.push({kind, url: u.href, text: (text || '').replace(/\s+/g, ' ').trim().slice(0, 60), bad});
};
for (const e of deepAll('a[href], area[href]')) add('link', e.getAttribute('href'), e.innerText || e.title || e.getAttribute('aria-label'), e);
for (const e of deepAll('img[src], source[src], video[src], audio[src]')) add('media', e.getAttribute('src'), e.alt, e);
for (const e of deepAll('img')) if (e.complete && e.naturalWidth === 0 && e.getAttribute('src')) {
  const hit = out.find(o => o.kind === 'media' && o.url === e.src); if (hit && !hit.bad) hit.bad = 'image did not load';
}
for (const e of deepAll('link[href]')) add((e.rel || 'link').split(' ')[0] === 'stylesheet' ? 'style' : 'head', e.getAttribute('href'), e.rel, e);
for (const e of deepAll('script[src]')) add('script', e.getAttribute('src'), '', e);
for (const e of deepAll('iframe[src]')) add('frame', e.getAttribute('src'), e.title, e);
return out;
"""

# Same-origin status checks from inside the page, so its cookies and sign-in
# apply. HEAD first, GET when a server refuses HEAD; eight at a time.
CHECK_JS = r"""
const [urls, ms] = arguments;
const one = async (u) => {
  for (const method of ['HEAD', 'GET']) {
    const ctl = new AbortController(); const t = setTimeout(() => ctl.abort(), ms);
    try {
      // the unwrapped fetch: link checks are not the page's traffic
      const r = await (window.__agentDeskRawFetch || window.fetch).call(window, u, {method, signal: ctl.signal, redirect: 'follow', cache: 'no-store'});
      if (method === 'HEAD' && (r.status === 405 || r.status === 501)) continue;
      return r.status;
    } catch (err) { return ctl.signal.aborted ? 'timeout' : 'error'; } finally { clearTimeout(t); }
  }
};
const res = {}; let i = 0;
await Promise.all(Array.from({length: 8}, async () => { while (i < urls.length) { const u = urls[i++]; res[u] = await one(u); } }));
return res;
"""

# Installed in the page by every verb (idempotent): errors, rejections, failed
# loads and console.error/warn go to a sessionStorage buffer, so a later
# command reads what happened in between, across reloads of the same site.
# Scripts here run in the page's own global, so the hook outlives the session.
# It can't see anything before it was installed (load-time errors of a page
# no verb has touched since it loaded).
# fetch and XMLHttpRequest are wrapped the same way for `net`: method, path
# (query string elided, it can carry tokens), status, time, type, size, and
# the first 300 characters of a failed response. Request bodies are never kept.
CONSOLE_KEY = '__agent_desk_console'
NET_KEY = '__agent_desk_net'
HOOK_JS = r"""
// Two halves with their own guards, so a page hooked by an older version
// still gets the request log. Returns [console fresh, net fresh].
// Nothing here may throw into page code or change what the page sees.
const KEY = '%s', NKEY = '%s';
const fresh = [false, false];
const page = () => location.protocol + '//' + location.host + location.pathname;  // no query: tokens live there
const text = (v) => {
  // duck-typed: the page's Error isn't this script's Error (instanceof fails across realms)
  try {
    if (v && typeof v === 'object' && typeof v.message === 'string' && 'name' in v) return v.name + ': ' + v.message;
    if (typeof v === 'string') return v;
    return JSON.stringify(v);
  } catch (e) { try { return String(v); } catch (e2) { return '?'; } }
};
if (!window.__agentDeskConsole) {
  window.__agentDeskConsole = Date.now();
  fresh[0] = true;
  const push = (kind, msg, src) => {
    try {
      const b = JSON.parse(sessionStorage.getItem(KEY) || '[]');
      b.push({t: Date.now(), kind, msg: String(msg).slice(0, 500), src: src || '', page: page()});
      sessionStorage.setItem(KEY, JSON.stringify(b.slice(-100)));
    } catch (e) {}  // storage off or full: nothing to record into
  };
  addEventListener('error', (e) => {
    const t = e.target;
    if (t && t !== window && t.tagName) push('load', 'failed to load ' + t.tagName.toLowerCase(), t.src || t.href || '');
    else push('error', e.error ? text(e.error) : e.message, (e.filename || '').split('/').pop() + (e.lineno ? ':' + e.lineno : ''));
  }, true);
  addEventListener('unhandledrejection', (e) => push('rejection', text(e.reason)));
  for (const level of ['error', 'warn']) {
    const orig = console[level];
    console[level] = function (...args) { push(level === 'warn' ? 'warn' : 'console', args.map(text).join(' ')); return orig.apply(this, args); };
  }
}
if (!window.__agentDeskNet) {
  window.__agentDeskNet = Date.now();
  fresh[1] = true;
  // zq: one JSON parse+stringify of <=200 entries per request on the main thread; fine for app testing,
  // batch the writes if a page with hundreds of requests a second ever stutters.
  const npush = (e) => {
    try {
      const b = JSON.parse(sessionStorage.getItem(NKEY) || '[]');
      e.page = page();
      b.push(e);
      sessionStorage.setItem(NKEY, JSON.stringify(b.slice(-200)));
    } catch (_) {}
  };
  const short = (u) => {
    try {
      const x = new URL(String(u), location.href);
      if (!/^(https?|wss?):$/.test(x.protocol)) return x.protocol + '…';  // data:, blob: carry their payload
      return ((x.origin === location.origin ? '' : x.origin) + x.pathname).slice(0, 200) + (x.search ? '?…' : '');
    } catch (_) {
      try { return String(u).split(/[?#]/)[0].slice(0, 200); } catch (_2) { return '?'; }
    }
  };
  const ctype = (h) => (h || '').split(';')[0].trim().slice(0, 80);
  const size = (h) => (h === null || h === '' || isNaN(+h)) ? null : +h;
  // The first 300 characters of a failed body from a clone, then cancel the
  // clone: the page's own copy is untouched and a large or streaming body is
  // not read to the end.
  const head = async (r) => {
    const rd = r.clone().body?.getReader();
    if (!rd) return '';
    const dec = new TextDecoder();
    let out = '';
    try {
      while (out.length < 300) {
        const {done, value} = await rd.read();
        if (done) break;
        out += dec.decode(value, {stream: true});
      }
    } finally { rd.cancel().catch(() => {}); }
    return out.slice(0, 300);
  };
  const ofetch = window.fetch;
  if (typeof ofetch === 'function') {
    try { Object.defineProperty(window, '__agentDeskRawFetch', {value: ofetch}); } catch (_) {}  // for links --check
    try {
      window.fetch = function (input, init) {
        let e = null, t0 = 0;
        try {
          const req = input && typeof input === 'object' && typeof input.url === 'string';
          const m = (init && init.method) || (req && input.method) || 'GET';
          e = {via: 'fetch', method: String(m).toUpperCase().slice(0, 10), url: short(req ? input.url : input)};
          t0 = performance.now();
        } catch (_) { e = null; }
        const p = ofetch.apply(window, arguments);  // `this` is undefined for a bare fetch(): Window only
        if (!e) return p;
        return p.then((r) => {
          try {
            Object.assign(e, {t: Date.now(), ms: Math.round(performance.now() - t0), status: r.status,
                              type: ctype(r.headers.get('content-type')), size: size(r.headers.get('content-length'))});
            if (r.type === 'opaque') e.status = 'opaque';
            else if (r.type === 'opaqueredirect') e.status = 'redirect';
            if (typeof e.status === 'number' && e.status >= 400) head(r).then((b) => { e.body = b; npush(e); }, () => npush(e));
            else npush(e);
          } catch (_) {}
          return r;
        }, (err) => {
          try {
            Object.assign(e, {t: Date.now(), ms: Math.round(performance.now() - t0),
                              status: err && err.name === 'AbortError' ? 'aborted' : 0, error: text(err).slice(0, 200)});
            npush(e);
          } catch (_) {}
          throw err;
        });
      };
    } catch (_) {}  // fetch not writable here: requests go unlogged
  }
  const XP = window.XMLHttpRequest && XMLHttpRequest.prototype;
  if (XP) {
    const reqs = new WeakMap();  // not an expando: the page never sees it
    const xopen = XP.open, xsend = XP.send;
    try {
      XP.open = function (m, u) {
        try { reqs.set(this, {via: 'xhr', method: String(m).toUpperCase().slice(0, 10), url: short(u)}); } catch (_) {}
        return xopen.apply(this, arguments);
      };
      XP.send = function () {
        const x = this, d = reqs.get(x);
        let ended = null, stopped = null, snap = null;
        if (d) {
          try {
            reqs.delete(x);  // one entry per open+send, even for a reused object
            const t0 = performance.now();
            stopped = (ev) => { d.stop = ev.type; };
            // Snapshot at readyState 4, before load/loadend: a page handler on
            // those can re-open the object (status back to 0) before ours runs.
            snap = () => {
              try {
                if (x.readyState !== 4 || d.status !== undefined) return;
                Object.assign(d, {t: Date.now(), ms: Math.round(performance.now() - t0), status: x.status,
                                  type: ctype(x.getResponseHeader('content-type')),
                                  size: size(x.getResponseHeader('content-length'))});
                if (x.status >= 400 && (x.responseType === '' || x.responseType === 'text')) d.body = x.responseText.slice(0, 300);
              } catch (_) {}
            };
            ended = () => {
              try {
                x.removeEventListener('readystatechange', snap);
                if (d.status === undefined) Object.assign(d, {t: Date.now(), ms: Math.round(performance.now() - t0), status: 0});
                if (d.stop) { d.status = d.stop === 'abort' ? 'aborted' : 0; delete d.body; if (d.stop !== 'abort') d.error = d.stop; }
                else if (d.status === 0) d.error = 'network error or blocked';
                delete d.stop;
                npush(d);
              } catch (_) {}
            };
            x.addEventListener('readystatechange', snap);
            for (const ev of ['abort', 'timeout', 'error']) x.addEventListener(ev, stopped, {once: true});
            x.addEventListener('loadend', ended, {once: true});
          } catch (_) {}
        }
        try {
          return xsend.apply(this, arguments);
        } catch (err) {  // send refused (wrong state) or a sync request failed: leave no listener behind
          try {
            for (const ev of ['abort', 'timeout', 'error']) x.removeEventListener(ev, stopped);
            x.removeEventListener('readystatechange', snap);
            x.removeEventListener('loadend', ended);
          } catch (_) {}
          throw err;
        }
      };
    } catch (_) {}
  }
}
return fresh;
""" % (CONSOLE_KEY, NET_KEY)

# Horizontal overflow at the current width: how far the page scrolls
# sideways, and the outermost elements that stick out past the right edge.
# Not counted: anything inside a scroller or clipper (overflow-x other than
# visible, e.g. a wide table in its own scroll box), position: fixed (it never
# widens the page), and pages whose html/body hide horizontal overflow.
OVERFLOW_JS = DEEP + r"""
const html = document.documentElement, body = document.body;
const W = html.clientWidth;  // without the vertical scrollbar
const sw = Math.max(html.scrollWidth, body ? body.scrollWidth : 0);
const hidden = [html, body].some(e => e && /hidden|clip/.test(getComputedStyle(e).overflowX));
if (sw <= W + 1 || hidden) return {over: 0, width: W, hidden: hidden && sw > W + 1, items: []};
const up = (e) => e.parentElement || (e.getRootNode && e.getRootNode().host) || null;
const name = (e) => {
  let n = e.tagName.toLowerCase();
  if (e.id) return n + '#' + e.id;
  const c = [...e.classList].slice(0, 2);
  return n + (c.length ? '.' + c.join('.') : '');
};
const path = (e) => {
  const parts = [];
  for (let a = e; a && a !== body && a !== html && parts.length < 3; a = up(a)) parts.unshift(name(a));
  return parts.join(' > ');
};
const contained = (e) => {
  for (let a = up(e); a && a !== body && a !== html; a = up(a))
    if (getComputedStyle(a).overflowX !== 'visible') return true;
  return false;
};
const bad = new Set();
for (const e of deepAll('body *').slice(0, 5000)) {
  const r = e.getBoundingClientRect();
  if (r.width < 1 || r.height < 1 || r.right <= W + 1) continue;
  const st = getComputedStyle(e);
  if (st.position === 'fixed' || st.display === 'contents' || contained(e)) continue;
  bad.add(e);
}
const outer = [...bad].filter(e => { for (let a = up(e); a; a = up(a)) if (bad.has(a)) return false; return true; });
return {over: sw - W, width: W, hidden: false,
        items: outer.slice(0, 3).map(e => ({path: path(e), width: Math.round(e.getBoundingClientRect().width),
                                            right: Math.round(e.getBoundingClientRect().right)}))};
"""

READ_VALUE_JS = DEEP + r"""
const e = byRef(arguments[0]);
if (!e) return null;
if (e.tagName === 'SELECT') return [...e.selectedOptions].map(o => o.text.trim()).join(', ');
if (e.isContentEditable) return e.innerText.replace(/\s+/g, ' ').trim();
return e.value;
"""

CHOOSE_JS = DEEP + r"""
const e = byRef(arguments[0]); const want = arguments[1].toLowerCase().trim(); const dry = arguments[2];
const opts = [...e.options];
let hit = opts.filter(o => o.text.trim().toLowerCase() === want);
if (!hit.length) hit = opts.filter(o => o.text.toLowerCase().includes(want) || o.value.toLowerCase() === want);
if (hit.length !== 1) return {error: hit.length ? 'several options match' : 'no option matches',
                              options: (hit.length ? hit : opts).map(o => o.text.trim()).slice(0, 20)};
if (dry) return {chose: hit[0].text.trim()};
e.value = hit[0].value;
e.dispatchEvent(new Event('input', {bubbles: true}));
e.dispatchEvent(new Event('change', {bubbles: true}));
return {chose: hit[0].text.trim()};
"""

# Where a real click on a control lands when WebDriver refuses to click it:
# {on: element, x, y} (from its middle: chromedriver's viewport origin ignores
# frames) if what is there is the control's own (a label, a widget's container),
# else {why} naming the other thing that covers it.
COVER_JS = NAMES + r"""
const e = arguments[0];
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
const inside = (x, y) => { for (; x; x = up(x)) if (x === y) return true; return false; };
const hitAt = (x, y) => { let h = document.elementFromPoint(x, y);
  while (h && h.shadowRoot) { const d = h.shadowRoot.elementFromPoint(x, y); if (!d || d === h) break; h = d; }
  return h; };
const middle = (x) => {  // WebDriver's: of the first box's visible part
  const r = x.getClientRects()[0];
  if (!r) return null;
  const x0 = Math.max(0, r.left), x1 = Math.min(innerWidth, r.right), y0 = Math.max(0, r.top), y1 = Math.min(innerHeight, r.bottom);
  return x1 > x0 && y1 > y0 ? [Math.floor((x0 + x1) / 2), Math.floor((y0 + y1) / 2)] : null;
};
const place = () => { e.scrollIntoView({block: 'center', behavior: 'instant'});
  const p = middle(e); return [p, p && hitAt(...p)]; };
const click = (x, y) => { const h = hitAt(x, y), on = middle(h) ? h : document.documentElement, m = middle(on);
  return {on, x: x - m[0], y: y - m[1]}; };
// The other control a click on h would work, looking up as far as root.
const other = (h, root) => { for (let x = h; x && x !== root; x = up(x))
  if (x !== e && x.matches('a[href],button,input,select,textarea,summary,[role=button],[role=link]')) return x;
  return null; };
let [p, h] = place();
const labels = [...(e.labels || [])];
if (h && (inside(h, e) || labels.some(l => inside(h, l) && !other(h, l)))) return click(...p);
if (/^(checkbox|radio)$/.test(e.type)) {
  for (const l of labels) {  // the label works it too: a spot of the label that is no link inside it
    l.scrollIntoView({block: 'center', behavior: 'instant'});
    for (const r of [l, ...l.querySelectorAll('*')].flatMap(x => [...x.getClientRects()]))
      for (const f of [.5, .1, .9, .3, .7]) {
        const x = Math.floor(r.left + r.width * f), y = Math.floor(r.top + r.height / 2), t = hitAt(x, y);
        if (t && inside(t, l) && !other(t, l)) return click(x, y);
      }
  }
  [p, h] = place();
}
const me = roleOf(e) + " '" + nameOf(e).slice(0, 60) + "'";
const page = (x) => x === document.body || x === document.documentElement;
if (!h || page(h)) return {why: me + ' has no spot on screen that takes a click (hidden, clipped or pointer-events: none)'};
if (inside(e, h)) return click(...p);
let w = up(e); while (!inside(h, w)) w = up(w);  // what holds both
const chain = []; for (let x = h; x !== w; x = up(x)) chain.push(x);
const top = chain[chain.length - 1];
// A field under a sibling drawn by the same small widget (a combo box's value or placeholder).
if (!page(w) && e.matches('input:not([type=submit],[type=button],[type=reset],[type=image]),select,textarea,'
    + '[role=combobox],[aria-haspopup=listbox],[contenteditable=true]')) {
  const a = w.getBoundingClientRect(), b = top.getBoundingClientRect(), o = other(h, w);
  const fields = [...w.querySelectorAll('input:not([type=hidden]),select,textarea,[role=combobox]')].filter(x =>
    x !== e && !inside(e, x) && !x.closest('[aria-hidden=true]') && x.getBoundingClientRect().width >= 2);
  if (a.height <= 120 && !fields.length && b.left >= a.left - 4 && b.right <= a.right + 4 && b.top >= a.top - 4
      && b.bottom <= a.bottom + 4 && !chain.some(x => getComputedStyle(x).position === 'fixed')
      && (!o || o.matches('[aria-haspopup],[aria-expanded],[aria-controls]'))) return click(...p);
}
const c = chain.filter(x => getComputedStyle(x).position !== 'static').pop() || top;
const text = squeeze(c.getAttribute('aria-label') || c.innerText || c.title).slice(0, 60);
return {why: me + ' is covered by ' + c.tagName.toLowerCase() + (c.id ? '#' + c.id : [...c.classList].slice(0, 2).map(k => '.' + k).join(''))
  + (text ? " '" + text + "'" : '') + '; deal with that first'};
"""

# What `scroll` can move: the containers a control sits in, then the page.
SCROLLERS = DEEP + r"""
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
const page = document.scrollingElement || document.documentElement;
const scrollers = (e) => { const out = [];  // innermost first, the page last
  for (let x = e; x && x !== page && x !== document.body; x = up(x))
    if (x.scrollHeight > x.clientHeight + 1 && /auto|scroll|overlay/.test(getComputedStyle(x).overflowY)) out.push(x);
  return out.concat(page); };
"""

SCROLL_JS = SCROLLERS + r"""
const [ref, dir, n] = arguments;
const s = scrollers(ref === null ? null : byRef(ref))[0], from = s.scrollTop;
const step = (s === page ? innerHeight : s.clientHeight) * .8 * n;
s.scrollTo({top: {down: from + step, up: from - step, top: 0, bottom: s.scrollHeight}[dir], behavior: 'instant'});
return new Promise(ok => setTimeout(() => ok({moved: Math.round(s.scrollTop - from),
  room: s.scrollHeight > s.clientHeight + 1,
  what: s === page ? 'the page' : s.tagName.toLowerCase() + (s.id ? '#' + s.id : [...s.classList].slice(0, 2).map(k => '.' + k).join(''))}), 300));
"""

SCROLL_TO_JS = SCROLLERS + r"""
const fold = (t) => (t || '').replace(/\s+/g, ' ').trim().toLowerCase(), want = fold(arguments[0]);
const pattern = new RegExp(want.split(' ').map(w => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('\\s+'), 'i');
const matches = function* (root) {  // the smallest elements holding the text, in page order
  let deeper = false;
  for (const c of root.children) {
    if (!c.getClientRects().length && getComputedStyle(c).display !== 'contents') continue;
    if (fold(c.innerText).includes(want)) { deeper = true; yield* matches(c); }
  }
  if (!deeper && root.nodeType === 1 && fold(root.innerText).includes(want)) yield root;
};
const spot = (e) => {  // the text's own box: a long <pre> is one element
  for (const t of e.childNodes) { const m = t.nodeType === 3 && pattern.exec(t.data);
    if (m) { const r = document.createRange(); r.setStart(t, m.index); r.setEnd(t, m.index + m[0].length); return r; } }
  return e;
};
const shown = (e) => { const r = spot(e).getBoundingClientRect();
  if (r.width < 2 || r.height < 2 || getComputedStyle(e).visibility === 'hidden') return false;
  if (e.checkVisibility && !e.checkVisibility({opacityProperty: true})) return false;
  for (let x = e; x && x !== document.body; x = up(x))
    if (getComputedStyle(x).overflowY !== 'visible' && x.getBoundingClientRect().height < 2) return false;
  return true; };
const box = (s) => { if (s === page) return [0, innerHeight]; const r = s.getBoundingClientRect(); return [r.top, r.bottom]; };
const inView = (e) => { const r = spot(e).getBoundingClientRect();
  return r.right > 0 && r.left < innerWidth && scrollers(e).every(s => { const [a, b] = box(s);
    return (r.top >= a - 1 && r.bottom <= b + 1) || (r.top <= a && r.bottom >= b); }); };
for (const root of [document.body, ...deepAll('*').map(e => e.shadowRoot).filter(Boolean)])
  for (const e of matches(root)) {
    if (!shown(e)) continue;
    const from = spot(e).getBoundingClientRect().top;
    if (!inView(e)) {
      e.scrollIntoView({block: 'center', behavior: 'instant'});
      for (const s of scrollers(e)) { const r = spot(e).getBoundingClientRect(), [a, b] = box(s);
        if (r.top < a || r.bottom > b) s.scrollBy({top: (r.top + r.bottom - a - b) / 2, behavior: 'instant'}); }
    }
    if (inView(e)) return {moved: Math.round(from - spot(e).getBoundingClientRect().top),
                           text: e.innerText.replace(/\s+/g, ' ').trim().slice(0, 100)};
  }
return null;
"""


def rt_path(runtime, name):
    return Path(runtime) / name


def session_name(runtime):
    """The named session this runtime dir belongs to; '' for main."""
    runtime = Path(runtime)
    return runtime.name if runtime.parent.name == 'sessions' else ''


def default_profile(runtime, engine):
    """A profile per session: one profile can't be open in two browsers at once."""
    name = session_name(runtime)
    return (STATE_HOME / 'sessions' / name if name else STATE_HOME) / engine


@contextlib.contextmanager
def port_lock(port):
    """Held from "is it free?" until our browser listens: two sessions starting on
    one port would otherwise both take the first listener for their own."""
    STATE_HOME.mkdir(parents=True, exist_ok=True, mode=0o700)
    with open(STATE_HOME / f'port-{port}.lock', 'w') as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        yield


def free_port():
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        return probe.getsockname()[1]


def log_tail(runtime, pid, lines=8):
    """What the app said before it died: the reason is there, not in our timeout."""
    try:
        text = rt_path(runtime, f'app-{pid}.log').read_text(errors='replace').strip()
    except OSError:
        return ''
    return '; its log ends:\n' + '\n'.join(text.splitlines()[-lines:]) if text else ' (it wrote nothing)'


def load_json(path, default):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return default


def save_json(path, value):
    tmp = Path(str(path) + '.tmp')
    tmp.write_text(json.dumps(value))
    tmp.chmod(0o600)
    tmp.replace(path)


def port_open(port):
    try:
        with socket.create_connection(('127.0.0.1', port), timeout=.5):
            return True
    except OSError:
        return False


def pid_alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except (OSError, ValueError, TypeError):
        return False


class Browser:
    def __init__(self, runtime, request, ask, port=None):
        self.runtime, self.request, self.ask = Path(runtime), request, ask
        self.info_file = rt_path(runtime, 'browser.json')
        self.info = load_json(self.info_file, {})
        self.explicit = bool(port or os.environ.get('AGENT_DESK_BROWSER_PORT'))
        self.port = int(port or os.environ.get('AGENT_DESK_BROWSER_PORT') or self.info.get('port') or DEFAULT_PORT)
        self.load_state()
        self.m = None

    def load_state(self):
        self.state_file = rt_path(self.runtime, f'browser-state-{self.port}.json')
        self.state = load_json(self.state_file, {})
        self.state.setdefault('next', 1)

    # ---- lifecycle -------------------------------------------------------
    def running(self):
        """The recorded Firefox is alive: its PID runs with our profile (PIDs get reused)."""
        pid = self.info.get('pid')
        try:
            cmdline = Path(f'/proc/{int(pid)}/cmdline').read_bytes().split(b'\0')
        except (OSError, ValueError, TypeError):
            return False
        profile = self.info.get('profile', '').encode()
        return bool(profile) and any(a == profile or a.endswith(b'=' + profile) for a in cmdline)

    def start(self, profile=None, binary=None, plain=False, url='about:blank', extensions=()):
        wanted = Path(profile).expanduser().absolute() if profile else None
        if self.info.get('pid') and not self.running():
            self.info = {}  # it died without `browser stop`: its browser and profile are no default
        if self.running() and binary and Path(binary).name != Path(self.info.get('binary') or 'firefox').name:
            raise RuntimeError(f"running {self.info.get('binary') or 'firefox'}; `browser stop` first")
        if extensions and engine_of(binary or self.info.get('binary')) != 'chromium':
            raise Usage('--extension needs Chromium: browser start --binary chromium --extension DIR')
        if self.running() and wanted and str(wanted) != self.info.get('profile'):
            raise RuntimeError(f"running with profile {self.info['profile']}; `browser stop` first")
        want_ext = sorted(str(Path(e).expanduser().absolute()) for e in extensions)
        if self.running() and extensions and want_ext != self.info.get('extensions'):
            self.stop()  # extensions load at startup only
        if self.running() and bool(self.info.get('plain')) == plain:
            name = Path(self.info.get('binary') or 'firefox').name
            return f"running {name} pid {self.info['pid']} port {self.info['port']}" + (' (plain)' if plain else '')
        if self.running():
            self.stop()
        if session_name(self.runtime) and not self.explicit:
            self.port = free_port()  # ports are shared by all sessions; 2899 is main's
            self.load_state()
        with port_lock(self.port):
            return self.launch(wanted, binary, plain, url, want_ext)

    def launch(self, wanted, binary, plain, url, want_ext):
        if port_open(self.port):  # not ours (ours was stopped above): never drive another browser
            raise RuntimeError(f'port {self.port} is already taken (a certs worker?); pass --port N')
        binary = binary or self.info.get('binary') or 'firefox'
        engine = engine_of(binary)
        default = default_profile(self.runtime, engine)
        last = self.info.get('profile') if engine_of(self.info.get('binary')) == engine else None
        profile = wanted or Path(last or default)
        profile.mkdir(parents=True, exist_ok=True, mode=0o700)
        DOWNLOADS.mkdir(parents=True, exist_ok=True)
        if engine == 'chromium':
            return self.start_chromium(binary, profile, plain, url, want_ext)
        prefs = {
            'browser.aboutwelcome.enabled': False, 'browser.startup.homepage_override.mstone': 'ignore',
            'browser.shell.checkDefaultBrowser': False, 'browser.sessionstore.resume_from_crash': False,
            'datareporting.policy.dataSubmissionPolicyBypassNotification': True,
            'toolkit.telemetry.reportingpolicy.firstRun': False, 'browser.tabs.warnOnClose': False,
            'signon.rememberSignons': False, 'zen.welcome-screen.seen': True,
            'marionette.port': self.port,
            'browser.download.folderList': 2, 'browser.download.dir': str(DOWNLOADS),
            'browser.download.useDownloadDir': True, 'browser.download.always_ask_before_handling_new_types': False,
        }
        css = profile / 'chrome' / 'userChrome.css'
        try:
            ours = not css.exists() or css.read_text().startswith(MIN_WIDTH_CSS.split('\n')[0])
        except (OSError, ValueError):  # a directory, unreadable, not UTF-8: not ours either way
            ours = False
        if ours:  # never a person's own stylesheet, nor its on/off pref
            css.parent.mkdir(exist_ok=True)
            css.write_text(MIN_WIDTH_CSS)
            prefs['toolkit.legacyUserProfileCustomizations.stylesheets'] = True  # for `viewport` < 500 px
        (profile / 'user.js').write_text(''.join(f'user_pref({json.dumps(k)}, {json.dumps(v)});\n' for k, v in prefs.items()))
        args = ['env', 'MOZ_CRASHREPORTER_DISABLE=1', binary, '--no-remote'] + ([] if plain else ['--marionette']) \
            + ['--profile', str(profile), url]
        pid = self.request('run', args)['pid']
        self.info = dict(pid=pid, port=self.port, profile=str(profile), binary=binary, plain=plain)
        save_json(self.info_file, self.info)
        if not plain:
            deadline = time.monotonic() + 30
            while not port_open(self.port):
                if time.monotonic() > deadline or not pid_alive(pid):
                    raise RuntimeError(f'Marionette did not open port {self.port}; see app-{pid}.log' + log_tail(self.runtime, pid))
                time.sleep(.3)
        return f'started pid {pid} port {self.port}' + (' (plain: no Marionette)' if plain else '')

    def start_chromium(self, binary, profile, plain, url, extensions):
        """Chromium with its DevTools port on 127.0.0.1 (as open to local
        processes as Marionette's), a private profile, downloads into DOWNLOADS
        and any unpacked extensions loaded."""
        for e in extensions:
            if not (Path(e) / 'manifest.json').is_file():
                raise Usage(f'{e} has no manifest.json: not an unpacked extension')
        prefs_file = profile / 'Default' / 'Preferences'
        prefs_file.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        prefs = load_json(prefs_file, {})
        prefs.setdefault('download', {}).update({'default_directory': str(DOWNLOADS), 'prompt_for_download': False})
        prefs.setdefault('browser', {})['check_default_browser'] = False
        prefs.setdefault('profile', {})['exit_type'] = 'Normal'  # no "restore pages?" bubble after a kill
        save_json(prefs_file, prefs)
        args = [binary, f'--user-data-dir={profile}', '--no-first-run', '--no-default-browser-check',
                '--ozone-platform=wayland', '--disable-features=TranslateUI', '--password-store=basic']
        if not plain:
            args += [f'--remote-debugging-port={self.port}', '--remote-debugging-address=127.0.0.1']
        if extensions:
            args.append('--load-extension=' + ','.join(extensions))
        pid = self.request('run', args + [url])['pid']
        self.info = dict(pid=pid, port=self.port, profile=str(profile), binary=binary, plain=plain,
                         engine='chromium', extensions=extensions)
        save_json(self.info_file, self.info)
        if not plain:
            deadline = time.monotonic() + 30
            while not port_open(self.port):
                if time.monotonic() > deadline or not pid_alive(pid):
                    raise RuntimeError(f'Chromium did not open its DevTools port {self.port}; see app-{pid}.log'
                                       + log_tail(self.runtime, pid))
                time.sleep(.3)
            exe = os.environ.get('AGENT_DESK_CHROMEDRIVER') or shutil.which('chromedriver') \
                or str(Path.home() / '.local/share/grabbit/bin/chromedriver')
            with socket.socket() as probe:  # a free port for chromedriver
                probe.bind(('127.0.0.1', 0))
                driver_port = probe.getsockname()[1]
            try:
                driver = self.request('run', [exe, f'--port={driver_port}', '--allowed-ips=127.0.0.1'])['pid']
            except RuntimeError as e:
                raise RuntimeError(f'chromedriver did not start ({e}); install it or set AGENT_DESK_CHROMEDRIVER') from None
            self.info.update(driver_pid=driver, driver_port=driver_port)
            save_json(self.info_file, self.info)
            deadline = time.monotonic() + 10
            while not port_open(driver_port):
                if time.monotonic() > deadline or not pid_alive(driver):
                    raise RuntimeError(f'chromedriver did not open port {driver_port}; see app-{driver}.log')
                time.sleep(.1)
        return f'started chromium pid {pid} port {self.port}' + (' (plain: no DevTools)' if plain else '') \
            + ''.join(f'\nextension {e}' for e in extensions)

    def extensions(self):
        """Loaded extensions with their ids and the pages to open, from the
        DevTools target list (service workers, background and extension pages)."""
        with urllib.request.urlopen(f'http://127.0.0.1:{self.port}/json/list', timeout=5) as r:
            targets = json.loads(r.read())
        found = {}
        for t in targets:
            u = t.get('url', '')
            if u.startswith('chrome-extension://'):
                ext_id = u.split('/')[2]
                found.setdefault(ext_id, set()).add(f"{t.get('type')}: {u}")
        rows, ours = [], {}
        for src in self.info.get('extensions') or []:
            try:
                ours[unpacked_id(src)] = (src, json.loads((Path(src) / 'manifest.json').read_text()))
            except (OSError, ValueError):
                continue
        for ext_id, (src, manifest) in ours.items():  # loaded by `start --extension`, listed even with no target
            pages = found.pop(ext_id, set())
            pop = (manifest.get('action') or manifest.get('browser_action') or {}).get('default_popup')
            opts = manifest.get('options_page') or (manifest.get('options_ui') or {}).get('page')
            pages |= {f'popup: chrome-extension://{ext_id}/{pop}'} if pop else set()
            pages |= {f'options: chrome-extension://{ext_id}/{opts}'} if opts else set()
            rows.append(f"{ext_id} {manifest.get('name', '')} ({src})" + ''.join(f'\n  {p}' for p in sorted(pages)))
        for ext_id, pages in sorted(found.items()):
            rows.append(f'{ext_id} (built in or from the profile)' + ''.join(f'\n  {p}' for p in sorted(pages)))
        return '\n'.join(rows) or 'no extension targets (an extension with no background or open page has none)'

    def stop(self):
        """Quit Firefox cleanly, so it writes cookies and session to the
        profile first (a killed Firefox lost a fresh sign-in): Marionette's Quit,
        or with no Marionette (signin) closing its windows. Kill only if it hangs."""
        pid = self.info.get('pid')
        if self.running():
            chromium = self.info.get('engine') == 'chromium'
            try:
                if port_open(self.port) and not chromium:
                    m = Marionette(self.port)
                    m.cmd('WebDriver:NewSession', {})
                    m.cmd('Marionette:Quit', {'flags': ['eAttemptQuit']})
            except (OSError, RuntimeError):
                pass
            app = Path(self.info.get('binary') or 'firefox').name.split('-')[0]
            deadline, closed = time.monotonic() + 15, set()
            while self.running() and time.monotonic() < deadline:
                if chromium or not port_open(self.port):  # its window may not be mapped yet: keep looking
                    for w in self.request('windows')['windows']:
                        if app in w['appId'].lower() and w['id'] not in closed:
                            self.request('close', [str(w['id'])])
                            closed.add(w['id'])
                time.sleep(.3)
            if self.running():
                self.request('kill', [str(pid)])
        if self.info.get('driver_pid') and pid_alive(self.info['driver_pid']):
            try:
                self.request('kill', [str(self.info['driver_pid'])])
            except RuntimeError:
                pass
        self.info_file.unlink(missing_ok=True)
        self.info = {k: v for k, v in self.info.items() if k in ('profile', 'binary', 'extensions')}
        return 'stopped'

    # ---- session ---------------------------------------------------------
    def connect(self):
        if not self.explicit and not self.running():
            raise RuntimeError('no agent browser is running; run `agent-desk browser start`')
        if not port_open(self.port):
            if self.info.get('plain') and self.running():
                raise RuntimeError('the browser runs without Marionette (sign-in); `browser start` after it')
            raise RuntimeError(f'no browser on port {self.port}; run `agent-desk browser start`')
        if self.info.get('engine') == 'chromium':
            self.m = ChromeDriver(self.port, self.info.get('driver_port'), self.info.get('session'))
        else:
            self.m = Marionette(self.port)
        self.m.cmd('WebDriver:NewSession', {
            # Flat: Marionette ignores the W3C {capabilities: {alwaysMatch}} form.
            # 'ignore' leaves a page's alert open for `dialog`; the default
            # dismisses it at the next command, before anyone saw it.
            'pageLoadStrategy': 'eager', 'unhandledPromptBehavior': 'ignore'})
        # A session can be left in chrome scope, which fails every content command
        # with "privileged scope" (certs NOTES); always start in content.
        self.m.cmd('Marionette:SetContext', {'value': 'content'})
        if isinstance(self.m, ChromeDriver) and self.m.session != self.info.get('session'):
            self.info['session'] = self.m.session
            save_json(self.info_file, self.info)
            try:  # downloads land where `download` looks, without a prompt
                self.m.cdp('Browser.setDownloadBehavior', {'behavior': 'allow', 'downloadPath': str(DOWNLOADS)})
            except RuntimeError:
                pass
        self.handles = self.m.cmd('WebDriver:GetWindowHandles')
        handle = self.state.get('handle')
        if handle in self.handles:
            self.m.cmd('WebDriver:SwitchToWindow', {'handle': handle})
            if self.dialog() is not None:  # the URL is unreadable under an alert: stay on this tab
                return
        if handle not in self.handles or self.url() is None:
            url = self.url()
            if url is None:  # privileged tab selected: use the last content tab
                for h in reversed(self.handles):
                    self.m.cmd('WebDriver:SwitchToWindow', {'handle': h})
                    url = self.url()
                    if url is not None:
                        break
            self.state['handle'] = self.m.cmd('WebDriver:GetWindowHandle')
            if strip(url or '') != strip(self.state.get('url') or ''):
                self.state['frame'] = None
        self.enter_frame()

    def close(self):
        if self.m:
            try:
                self.state['url'] = self.m.cmd('WebDriver:GetCurrentURL')
            except (OSError, RuntimeError):
                pass
            self.m.close()
        save_json(self.state_file, self.state)

    def top(self):
        self.state['frame'] = None
        self.m.cmd('WebDriver:SwitchToFrame', {'id': None})

    def url(self):
        """None on privileged pages (about:newtab etc. refuse content commands)."""
        try:
            u = self.m.cmd('WebDriver:GetCurrentURL')
        except RuntimeError:
            return None
        return None if (u.startswith('about:') and u != 'about:blank') or u.startswith('chrome://') else u

    def key(self):
        return f"{self.state.get('handle')}|{self.state.get('frame')}"

    # ---- page model ------------------------------------------------------
    def snapshot(self, rebase=True):
        """rebase=False keeps the role/name each number had when last listed,
        so a press on a number whose control changed keeps refusing until the
        agent lists the page again."""
        result = self.m.js(SNAPSHOT_JS, self.state['next'])
        self.state['next'] = result['next']
        items = {str(i['n']): i for i in result['items']}
        refs = self.state.setdefault('refs', {})
        old = refs.pop(self.key(), {})  # re-inserted last, so pruning keeps it
        fresh = {n: [i['role'], i['name']] for n, i in items.items()}
        refs[self.key()] = fresh if rebase else {n: old.get(n, fp) for n, fp in fresh.items()}
        for stale in list(refs)[:-8]:  # this tab/frame plus a few others
            del refs[stale]
        save_json(self.state_file, self.state)  # the counter must survive a killed command
        return items

    def settle(self, timeout=8):
        """Until the page stops changing: loaded, and the text and control count
        steady over two polls (SPAs render after readyState says complete)."""
        end, last, steady = time.monotonic() + timeout, None, 0
        while time.monotonic() < end:
            try:
                now = self.m.js('return [document.readyState, document.body ? document.body.innerText.length : 0,'
                                ' document.querySelectorAll("*").length]')
            except RuntimeError as error:
                if 'alert' in str(error).lower():
                    return
                now = None
            if now and now[0] == 'complete' and now == last:
                steady += 1
                if steady >= 2:
                    return
            else:
                steady = 0
            last = now
            time.sleep(.3)

    def wait(self, text=None, gone=None, control=None, url=None, sel=None, timeout=10.0):
        """Poll until every given condition holds (they AND). For async UI
        after a press or key, where `settle` can't know what to wait for."""
        def unmet():
            missing = []
            if url is not None and url not in (self.url() or ''):
                missing.append(f'url containing {url!r}')
            if sel is not None and not self.m.js(DEEP + 'return deepAll(arguments[0]).length;', sel):
                missing.append(f'selector {sel!r}')
            if text is not None or gone is not None:
                page = squeeze(self.m.js(TEXT_JS)).casefold()  # raises mid-navigation: busy, not gone
                if text is not None and squeeze(text).casefold() not in page:
                    missing.append(f'text {text!r}')
                if gone is not None and squeeze(gone).casefold() in page:
                    missing.append(f'text {gone!r} still shown')
            if control is not None:
                want = control.casefold()
                if not any(want in i['name'].casefold() for i in self.snapshot(rebase=False).values()):
                    missing.append(f'control {control!r}')
            return missing
        start = time.monotonic()
        while True:
            shown = self.dialog()
            if shown is not None:
                raise Stale(f'a dialog is open: {shown!r} (answer: browser dialog accept|dismiss [--text T])')
            try:
                missing = unmet()
            except RuntimeError as error:
                if sel is not None and re.search(r'not a valid selector|SyntaxError', str(error)):
                    raise Usage(f'bad --sel {sel!r}: {error}') from None
                missing = [f'page busy ({str(error)[:60]})']  # mid-navigation: try again
            took = time.monotonic() - start
            if not missing:
                return f'ready after {took:.1f}s\n' + self.in_view()
            if took >= timeout:
                tail = [l for l in self.page_lines() if l.strip()][-6:]
                raise Stale(f'timed out after {timeout:g}s waiting for ' + ', '.join(missing) +
                            '\npage ends with: ' + (' | '.join(l[:80] for l in tail) or '(no text)'))
            time.sleep(.3)

    def dialog(self):
        try:
            return self.m.cmd('WebDriver:GetAlertText')
        except RuntimeError:
            return None

    def resolve(self, ref, role=None):
        items = self.snapshot(rebase=False)
        if ref.isdigit():
            item = items.get(ref)
            if item is None:
                raise Stale(f'control {ref} is gone or hidden; run `agent-desk browser controls` again')
            return item
        want = ref.casefold()
        pool = [i for i in items.values() if not role or i['role'] == role]
        hits = [i for i in pool if i['name'].casefold() == want] or \
               [i for i in pool if want in i['name'].casefold()]
        if len(hits) == 1:
            return hits[0]
        if not hits:
            raise Stale(f'no control named {ref!r}' + (f' with role {role}' if role else ''))
        raise Stale(f'{len(hits)} controls match {ref!r}; press one by number:\n' +
                    '\n'.join(fmt(dict(i, dup=True)) for i in hits[:12]))

    def element(self, n):
        found = self.m.js(DEEP + 'return byRef(arguments[0]);', str(n))
        if not found:
            raise Stale(f'control {n} is gone; run controls again')
        return found[ELEM]

    # ---- reports ---------------------------------------------------------
    def in_view(self, limit=40):
        items = [i for i in self.snapshot().values() if i['view'] == 'in']
        lines = [fmt(i) for i in items[:limit]]
        if len(items) > limit:
            lines.append(f'… {len(items) - limit} more in view (controls --limit N)')
        return '\n'.join(lines) or '(no controls in view; try `controls --all` or `read`)'

    def page_lines(self):
        try:
            return self.m.js(TEXT_JS)[:200000].split('\n')
        except RuntimeError:
            return []

    def changes(self, before, url_before, lines_before):
        """What the action did: the page it led to, or the controls that are
        new, changed and gone. This is the check that the action worked."""
        self.settle()
        text = self.dialog()
        if text is not None:
            return f'dialog: {text!r}  (answer: browser dialog accept|dismiss [--text T])'
        url = self.url() or ''
        if strip(url) != strip(url_before):
            self.top()
            title = self.m.cmd('WebDriver:GetTitle')
            return '\n'.join([f'navigated → {url} | {title}'] + self.new_tabs() + [self.in_view()])
        after = self.snapshot()
        new = [after[n] for n in after if n not in before]
        gone = [before[n] for n in before if n not in after]
        changed = [after[n] for n in after if n in before and
                   (after[n]['value'], after[n]['states'], after[n]['name']) !=
                   (before[n]['value'], before[n]['states'], before[n]['name'])]
        out = self.new_tabs()
        if new:
            out.append(f'new ({len(new)}):')
            out += ['  ' + fmt(i) for i in new[:25]] + ([f'  … {len(new) - 25} more'] if len(new) > 25 else [])
        if changed:
            out.append(f'changed ({len(changed)}):')
            out += ['  ' + fmt(i) for i in changed[:25]]
        if gone:
            out.append(f'gone ({len(gone)}): ' + ', '.join(f"{i['n']} {i['name'][:30]!r}" for i in gone[:10]) +
                       (' …' if len(gone) > 10 else ''))
        unchanged = len(after) - len(new) - len(changed)
        seen = set(lines_before)
        added = [l for l in self.page_lines() if l.strip() and l not in seen]
        if added:
            out.append(f'text added ({len(added)} lines): ' +
                       ' | '.join(l[:80] for l in added[:5]) + (' …' if len(added) > 5 else ''))
        out.append(f'unchanged: {unchanged} controls' if out else
                   f'no change in the page\'s {unchanged} controls or text (check with `shot`)')
        return '\n'.join(out)

    def new_tabs(self):
        """A line for each tab or window opened since this command began,
        numbered as `tab N` will take it. The current tab stays current."""
        old, self.handles = self.handles, self.m.cmd('WebDriver:GetWindowHandles')
        out = []
        for i, h in enumerate(self.handles):
            if h in old:
                continue
            where, end = 'about:blank', time.monotonic() + 2
            try:
                self.m.cmd('WebDriver:SwitchToWindow', {'handle': h})
                while where == 'about:blank' and time.monotonic() < end:  # its load may not have begun
                    time.sleep(.1)
                    where = self.m.cmd('WebDriver:GetCurrentURL')
                where += f" | {self.m.cmd('WebDriver:GetTitle')}"
            except RuntimeError:  # closed again, or a dialog is open in it
                pass
            out.append(f'new tab {i}: {where} (browser tab {i} switches to it)')
        if out:
            self.m.cmd('WebDriver:SwitchToWindow', {'handle': self.state['handle']})
            self.enter_frame()
        return out

    # ---- actions ---------------------------------------------------------
    def click(self, eid):
        """A click a person could make. Where WebDriver sees something else on
        top, click that spot for real if it belongs to the control, else refuse."""
        self.m.js('arguments[0].scrollIntoView({block: "center"})', {ELEM: eid})
        for pause in (.4, 0):  # once more: an animation may be passing
            try:
                self.m.cmd('WebDriver:ElementClick', {'id': eid})
                return
            except RuntimeError as error:
                if 'intercepted' not in str(error) and 'not interactable' not in str(error):
                    raise
            time.sleep(pause)
        got = self.m.js(COVER_JS, {ELEM: eid})
        if 'why' in got:
            raise Stale(got['why'])
        self.pointer([{'type': 'pointerMove', 'origin': got['on'], 'x': got['x'], 'y': got['y'], 'duration': 0},
                      {'type': 'pointerDown', 'button': 0}, {'type': 'pointerUp', 'button': 0}])

    def scroll(self, where, pages=1, control=None):
        ref = None if control is None else str(self.resolve(control)['n'])
        got = self.m.js(SCROLL_JS, ref, where, pages)
        what, moved = got['what'], got['moved']
        if moved:
            said = f'scrolled {what} {"down" if moved > 0 else "up"} {abs(moved)} px'
        elif got['room']:
            said = f'nothing moved: {what} is already at the {"top" if where in ("up", "top") else "end"}'
        else:
            said = f'nothing moved: {what} has nothing to scroll' + \
                (' (a list inside it: --control N, a control in that list)' if ref is None else '')
        return f'{said}\n' + self.in_view()

    def scroll_to(self, text):
        got = self.m.js(SCROLL_TO_JS, text)
        if not got:
            raise Stale(f'no visible text {text!r} in this frame (`read` shows its text)')
        moved = got['moved']
        return (f'scrolled {"down" if moved > 0 else "up"} {abs(moved)} px to' if moved else
                'nothing moved: already in view:') + f' {got["text"]!r}\n' + self.in_view()

    def target(self, ref, role=None, text=None):
        """The control a press or fill acts on, after every check that needs no
        input: a number still naming what was listed, enabled, and for text
        no key codes and no secret field."""
        if text and PRIVATE_USE.search(text):
            raise Refused('text holds WebDriver key codes (U+E000-U+F8FF); send keys with `key`')
        item = self.resolve(ref, role)
        n = str(item['n'])
        known = self.state['refs'].get(self.key(), {}).get(n)
        if ref.isdigit() and known and known != [item['role'], item['name']]:
            raise Stale(f'control {n} changed since it was listed (now {item["role"]} {item["name"]!r}); '
                        'run controls again')
        if 'disabled' in item['states']:
            raise Stale(f'control {n} is disabled')
        if text is not None and 'secret' in item['states'] and os.environ.get('AGENT_DESK_SECRET_FIELDS') != 'allow':
            raise Refused(f'{item["role"]} {item["name"]!r} takes a secret; never fill one. '
                          'Ask the person (`agent-desk ask`) to type it under Take control.')
        return item

    def set_value(self, item, text):
        """Put text in a field (a <select> by option text, a check box or radio
        by on/off) and return (what it holds now, what was meant)."""
        n = str(item['n'])
        if item['role'] == 'file chooser':
            raise Usage(f'{n} is a file chooser: use `browser upload {n} PATH`')
        if item['role'] in ('check box', 'radio button'):
            on = ON_OFF.get(text.strip().lower())
            if on is None:
                raise Usage(f'{item["role"]} {n} takes on or off, not {text!r}')
            state = lambda: self.m.js(DEEP + CHECKED_JS, n)  # noqa: E731
            if state() != on:
                self.click(self.element(n))
                end = time.monotonic() + 1  # an app may set aria-checked after the click
                while state() != on and time.monotonic() < end:
                    time.sleep(.1)
            return ('on' if state() else 'off'), ('on' if on else 'off')
        if item['role'] in ('combo box', 'list box') and self.m.js(DEEP + 'return byRef(arguments[0]).tagName', n) == 'SELECT':
            got = self.m.js(CHOOSE_JS, n, text, False)
            if 'error' in got:
                raise Stale(f"{got['error']} {text!r}; options: " + ', '.join(got['options']))
            want = got['chose']
        else:
            eid = self.element(n)
            self.m.js('arguments[0].scrollIntoView({block: "center"})', {ELEM: eid})
            self.m.cmd('WebDriver:ElementClear', {'id': eid})
            if text:
                self.m.cmd('WebDriver:ElementSendKeys', {'id': eid, 'text': text})
            want = text
        return self.m.js(READ_VALUE_JS, n), want

    def upload(self, ref, sel, paths, confirmed):
        """Set files on an <input type=file> without its native dialog (which
        nothing on the agent desktop can operate). Files outside the scratch
        places go to a web page only with --confirmed: this reads local files."""
        files, outside = upload_files(paths, Path.cwd(), Path.home())
        if outside and not confirmed:
            raise Refused(f'{outside[0]} is outside /tmp, the working directory and ~/Downloads/agent-desk, or '
                          'hidden (a dot path); uploading sends it to the page. Tell the person which file goes '
                          'where, and repeat with --confirmed only after they agree.')
        if sel is not None:
            found = self.m.js(DEEP + "return deepAll(arguments[0]).find(e => e.type === 'file') || null;", sel)
            if not found:
                raise Stale(f'no file input matches {sel!r} in this frame')
            eid, label = found[ELEM], sel
        else:
            item = self.target(ref)
            if item['role'] != 'file chooser':  # a styled button or label: the input it stands for
                found = self.m.js(DEEP + r"""const e = byRef(arguments[0]);
                  const l = e && e.closest('label');  // only what this control is or labels
                  const f = e && (e.control || e.querySelector('input[type=file]') || (l && l.control));
                  return f && f.type === 'file' ? f : null;""", str(item['n']))
                if not found:
                    raise Stale(f'{item["role"]} {item["name"]!r} is not a file chooser and labels none; '
                                'try `upload --sel "input[type=file]"`')
                eid = found[ELEM]
            else:
                eid = self.element(item['n'])
            label = f'{item["n"]} {item["name"]!r}'
        multiple = self.m.js('return arguments[0].multiple', {ELEM: eid})
        if len(files) > 1 and not multiple:
            raise Usage(f'{label} takes one file')
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        self.m.cmd('WebDriver:ElementSendKeys', {'id': eid, 'text': '\n'.join(map(str, files))})
        got = self.m.js('return [...arguments[0].files].map(f => [f.name, f.size])', {ELEM: eid})
        if sorted(n for n, _ in got) != sorted(f.name for f in files):
            raise RuntimeError(f'{label} holds {[n for n, _ in got]}, not {[f.name for f in files]}')
        return f'{label} has ' + ', '.join(f'{n} ({size} bytes)' for n, size in got) + '\n' + \
            self.changes(before, url_before, lines)

    def pointer(self, steps):
        """One pointer action sequence (moves relative to elements, down, up,
        pauses), then release whatever it left pressed."""
        try:
            self.m.cmd('WebDriver:PerformActions', {'actions': [
                {'type': 'pointer', 'id': 'agent-desk', 'parameters': {'pointerType': 'mouse'}, 'actions': steps}]})
        finally:
            try:
                self.m.cmd('WebDriver:ReleaseActions')
            except RuntimeError:
                pass  # the action's own error is the one to report

    def hover(self, ref, role=None):
        item = self.target(ref, role)
        n = str(item['n'])
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        eid = self.element(n)
        self.m.js('arguments[0].scrollIntoView({block: "center"})', {ELEM: eid})
        self.pointer([{'type': 'pointerMove', 'origin': {ELEM: eid}, 'x': 0, 'y': 0, 'duration': 100},
                      {'type': 'pause', 'duration': 300}])
        return f'hovering {n} {item["role"]} {item["name"]!r} (until the next pointer action)\n' + \
            self.changes(before, url_before, lines)

    def drag(self, src, dst, confirmed=False):
        a, b = self.target(src), self.target(dst)
        if not confirmed and DESTRUCTIVE_RE.search(b['name']):
            raise Refused(f'dropping on {b["role"]} {b["name"]!r} can delete data. Tell the person what would be '
                          'lost; drag again with --confirmed only after they confirm.')
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        ea, eb = self.element(a['n']), self.element(b['n'])
        # Both ends must be in the viewport for element-relative pointer moves.
        self.m.js('arguments[0].scrollIntoView({block: "center"}); arguments[1].scrollIntoView({block: "nearest"})',
                  {ELEM: ea}, {ELEM: eb})
        # Marionette's pointer actions never start an HTML5 drag (draggable=true):
        # those get the drag events a browser would send, sharing one DataTransfer.
        html5 = self.m.js(HTML5_DRAG_JS, {ELEM: ea}, {ELEM: eb})
        how = ('pointer' if html5 is None else 'HTML5 drag events' if html5 else
               'HTML5 drag events; the target did not accept the drop')
        if how == 'pointer':
            self.pointer(drag_steps({ELEM: ea}, {ELEM: eb}))
        return f'dragged {a["n"]} {a["name"]!r} onto {b["n"]} {b["name"]!r} ({how})\n' + \
            self.changes(before, url_before, lines)

    def storage(self, clear=None, confirmed=False):
        """The current origin's cookies, localStorage, sessionStorage and
        IndexedDB: names and counts only (values are often tokens), or cleared.
        Cookies go by the page's domain, as WebDriver scopes them."""
        self.m.cmd('WebDriver:SwitchToFrame', {'id': None})  # the page's origin, not a chosen frame's
        try:
            return self._storage(clear, confirmed)
        finally:
            self.enter_frame()

    def _storage(self, clear, confirmed):
        url, blocked = self.url(), []
        if not url or not url.startswith(('http://', 'https://')):
            raise Stale(f'storage needs an http(s) page, not {url or "a privileged page"}; open the site first')
        if clear is not None:
            if not confirmed:
                raise Refused('clearing ' + ', '.join(sorted(clear)) + f' for {url} ends sign-ins and loses saved '
                              'state. Tell the person; repeat with --confirmed only after they agree.')
            if 'cookies' in clear:
                self.m.cmd('WebDriver:DeleteAllCookies')
            # Resolve with strings: an IDB event can't be serialized back to us.
            blocked = self.m.js(r"""const [local, session, idb] = arguments;
              if (local) localStorage.clear();
              if (session) sessionStorage.clear();
              if (!idb || !indexedDB.databases) return [];
              return indexedDB.databases().then(ds => Promise.all(ds.map(d => new Promise(ok => {
                const r = indexedDB.deleteDatabase(d.name);
                r.onsuccess = r.onerror = () => ok(null); r.onblocked = () => ok(d.name); }))))
                .then(names => names.filter(Boolean));""", 'local' in clear, 'session' in clear, 'idb' in clear)
        cookies = self.m.cmd('WebDriver:GetCookies')
        web = self.m.js(r"""return (indexedDB.databases ? indexedDB.databases() : Promise.resolve([])).then(ds =>
            [Object.keys(localStorage), Object.keys(sessionStorage).filter(k => !arguments[0].includes(k)), ds.map(d => d.name)]);""",
                        [CONSOLE_KEY, NET_KEY])  # the hook's buffers aren't the site's state
        def names(xs):
            return ', '.join(x[:40] for x in xs[:20]) + (f' … {len(xs) - 20} more' if len(xs) > 20 else '')
        rows = [f'{"cleared " + ", ".join(sorted(clear)) + " for " if clear else ""}{strip(url)}',
                f'cookies ({len(cookies)}): ' + names([c['name'] + (' [httpOnly]' if c.get('httpOnly') else '')
                                                       for c in cookies]),
                f'localStorage ({len(web[0])}): {names(web[0])}',
                f'sessionStorage ({len(web[1])}): {names(web[1])}',
                f'IndexedDB ({len(web[2])}): {names(web[2])}']
        if clear is not None and blocked:
            rows.append(f'IndexedDB {names(blocked)} NOT deleted: this page holds it open. Open a page of the same '
                        'site that does not use it (e.g. a 404 path) and run `storage clear --idb` there')
        return '\n'.join(rows) + '\n(values are not shown; other domains\' cookies and service workers are untouched)'

    def check_value(self, item, value, confirmed):
        """What set_value would refuse, found without changing the page."""
        n, label = str(item['n']), f'{item["role"]} {item["n"]} {item["name"]!r}'
        if item['role'] == 'file chooser':
            raise Usage(f'{n} is a file chooser: use `browser upload {n} PATH`')
        if 'read-only' in item['states']:
            raise Stale(f'{label} is read-only')
        if item['role'] in ('check box', 'radio button'):
            if value.strip().lower() not in ON_OFF:
                raise Usage(f'{label} takes on or off, not {value!r}')
            if not confirmed and DESTRUCTIVE_RE.search(item['name']) and \
                    self.m.js(DEEP + CHECKED_JS, n) != ON_OFF[value.strip().lower()]:
                raise Refused(f'{label} can delete data or spend money when changed. Tell the person; repeat with '
                              '--confirmed only after they confirm.')
        if item['role'] in ('combo box', 'list box') and self.m.js(DEEP + 'return byRef(arguments[0]).tagName', n) == 'SELECT':
            got = self.m.js(CHOOSE_JS, n, value, True)
            if 'error' in got:
                raise Stale(f"{label}: {got['error']} {value!r}; options: " + ', '.join(got['options']))

    def links(self, check, external, limit, timeout):
        text, dead = self.link_report(check, external, limit, timeout)
        if dead:
            print(text, flush=True)  # before main's error line on stderr
            raise RuntimeError(f'{len(dead)} dead references')
        return text

    def link_report(self, check, external, limit, timeout):
        """The page's links, images, styles, scripts and frames, and with check
        the dead ones as (status, item). Other hosts only with external."""
        items = self.m.js(LINKS_JS)
        if not items:
            return 'no links', []
        here = self.url() or ''
        origin = re.match(r'^[a-z]+://[^/]*', here)
        origin = origin[0] if origin and here.startswith('http') else None
        counts = {}
        for i in items:
            counts[i['kind']] = counts.get(i['kind'], 0) + 1
        head = f'{len(items)} references (' + ', '.join(f'{k} {v}' for k, v in sorted(counts.items())) + ')'
        if not check:
            rows = [f'{i["kind"]:6} {i["url"][:110]}' + (f'  {i["text"]!r}' if i['text'] else '') +
                    (f'  [{i["bad"]}]' if i.get('bad') else '') for i in items[:limit]]
            more = [f'… {len(items) - limit} more (--limit N)'] if len(items) > limit else []
            return '\n'.join([head] + rows + more), []
        status = {}
        todo = [i['url'] for i in items if not i.get('bad')][:limit]
        same = [u for u in todo if origin and u.startswith(origin + '/') or u == origin]
        if same:
            self.m.cmd('WebDriver:SetTimeouts', {'script': int((timeout + 2) * 1000 * (len(same) // 8 + 1) * 2)})
            status.update(self.m.js('return (async () => {' + CHECK_JS + '})()', same, int(timeout * 1000)))
        for u in todo:
            if u.startswith('file:'):
                status[u] = 200 if Path(urllib.parse.unquote(urllib.parse.urlsplit(u).path)).exists() else 404
        others = [u for u in todo if u not in status and re.match(r'^https?:', u)]
        if external and others:
            with concurrent.futures.ThreadPoolExecutor(8) as pool:
                status.update(zip(others, pool.map(lambda u: http_status(u, timeout), others)))
        dead, blocked, skipped = [], [], []
        for i in items:
            st = i.get('bad') or status.get(i['url'])
            if i.get('bad') or st in ('error', 'timeout') or isinstance(st, int) and st >= 400 and st not in (401, 403, 429):
                dead.append((st, i))
            elif st in (401, 403, 429):
                blocked.append((st, i))
            elif st is None and not i['url'].startswith(('mailto:', 'tel:', 'javascript:', 'data:', 'blob:', 'about:')):
                skipped.append(i)
        out = [head, f'checked {len(status)}: {len(dead)} dead, {len(blocked)} refused (401/403/429: signed out or '
                     'a bot wall, not dead)' + (f', {len(skipped)} on other hosts not checked (--external)'
                                                if skipped and not external else '')]
        out += [f'DEAD {str(st):8} {i["kind"]:6} {i["url"][:100]}' + (f'  {i["text"]!r}' if i['text'] else '')
                for st, i in dead]
        out += [f'refused {st} {i["kind"]:6} {i["url"][:100]}' for st, i in blocked[:10]]
        return '\n'.join(out), dead

    def report(self, out, check_links=True, force=False):
        """One folder of QA evidence for the current page: full screenshot,
        console (kept, not cleared), link check, controls, text and report.md.
        Fails (exit 1) on page errors or dead references."""
        out = Path(out).expanduser().absolute()
        if out.exists() and (not out.is_dir() or any(out.iterdir())) and not force:
            raise Usage(f'{out} exists and is not an empty directory (--force writes into it)')
        out.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.m.cmd('WebDriver:SwitchToFrame', {'id': None})  # the page, not a chosen frame (kept for later verbs)
        url, title = self.url() or '', self.m.cmd('WebDriver:GetTitle')
        shot = self.shot(True, out / 'page.png')
        entries, fresh = self.console_entries(keep=True)
        # Only this page's errors decide; the buffer also holds the site's other pages.
        errors = [e for e in entries if e.get('kind') in ('error', 'rejection', 'load') and e.get('page') == page_key(url)]
        requests, _ = self.net_entries(keep=True)
        bad = [e for e in requests if failed_request(e) and e.get('page') == page_key(url)]
        links, dead = self.link_report(True, False, 200, 8) if check_links else ('(not checked: --no-links)', [])
        files = {'console.txt': format_console(entries, 200) + ('\n(recording started just now: nothing before it '
                                                               'was seen)' if fresh else ''),
                 'net.txt': format_net(requests, page_key(url), 200, False, None, True),
                 'links.txt': links, 'controls.txt': controls(self, True, None, None, 500),
                 'page.txt': self.m.js(TEXT_JS)}
        files['report.md'] = render_report(url, title, shot.split(' ', 1)[1], errors, dead, fresh, bad)
        for name, text in files.items():
            path = out / name
            path.write_text(text + '\n')
            path.chmod(0o600)  # page text can hold personal data
        (out / 'page.png').chmod(0o600)
        verdict = files['report.md'].split('\n')[2]
        summary = f'{out}: {verdict}\n' + '\n'.join(sorted(files) + ['page.png'])
        if errors or dead:
            print(summary, flush=True)
            raise RuntimeError(verdict)
        return summary

    def hook(self):
        """Start recording page errors and requests in this document:
        [console fresh, net fresh]; [None, None] on pages that refuse scripts
        (privileged pages, a dialog open)."""
        try:
            got = self.m.js(HOOK_JS)
        except RuntimeError:
            return [None, None]
        return got if isinstance(got, list) and len(got) == 2 else [None, None]

    def console_entries(self, keep):
        """(entries recorded so far, whether recording only started now)."""
        fresh = self.hook()[0]
        entries = self.m.js(f"const b = JSON.parse(sessionStorage.getItem('{CONSOLE_KEY}') || '[]');"
                            + ('' if keep else f"sessionStorage.removeItem('{CONSOLE_KEY}');") + 'return b;') or []
        return entries, fresh

    def console(self, keep, limit):
        entries, fresh = self.console_entries(keep)
        here = page_key(self.url() or '')
        for e in entries:  # the buffer spans the site: name other pages
            if e.get('page') and e['page'] != here:
                e['msg'] = f"[{e['page'].split('/', 3)[-1] or '/'}] {e.get('msg', '')}"
        note = ('(recording started just now in this document: earlier errors, including load-time ones, '
                'were not seen; repeat after the action)') if fresh else \
            '(recording since the first browser command on this page; load-time errors before it are missed)'
        return format_console(entries, limit) + '\n' + note

    def net_entries(self, keep):
        """(requests recorded so far, whether recording only started now)."""
        fresh = self.hook()[1]
        entries = self.m.js(f"const b = JSON.parse(sessionStorage.getItem('{NET_KEY}') || '[]');"
                            + ('' if keep else f"sessionStorage.removeItem('{NET_KEY}');") + 'return b;') or []
        return entries, fresh

    def net(self, keep, limit, failed, match, body):
        entries, fresh = self.net_entries(keep)
        note = ('(recording started just now in this document: earlier requests were not seen; '
                'repeat after the action)') if fresh else \
            '(fetch/XHR since the first browser command on this page; page loads, images and beacons are not listed)'
        return format_net(entries, page_key(self.url() or ''), limit, failed, match, body) + '\n' + note

    def fill(self, pairs, confirmed=False):
        """Several fields in one call. Every field is resolved and checked
        before anything is typed, so a refusal leaves the form untouched; a
        field that doesn't take its value is reported and the rest still filled."""
        items = [(self.target(ref, text=value), value) for ref, value in pairs]
        if len({i['n'] for i, _ in items}) != len(items):
            raise Usage('two of those names are the same control; name each field once')
        for item, value in items:  # everything that can refuse, before anything is typed
            self.check_value(item, value, confirmed)
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        rows, bad = [], 0
        for item, value in items:
            try:
                got, want = self.set_value(item, value)
            except Stale as error:  # covered: say so, with what the other fields took
                bad += 1
                rows.append(f'FAILED   {item["n"]} {item["role"]} {item["name"][:40]!r}: {error}')
                continue
            ok = squeeze(got) == squeeze(want)
            bad += not ok
            rows.append(f'{"ok      " if ok else "MISMATCH"} {item["n"]} {item["role"]} {item["name"][:40]!r} = {got!r}' +
                        ('' if ok else f' (sent {want!r}: autocomplete or a mask rewrote it)'))
        out = '\n'.join(rows) + '\n' + self.changes(before, url_before, lines)
        if bad:
            print(out, flush=True)  # before main's error line on stderr
            raise RuntimeError(f'{bad} of {len(items)} fields did not take their value')
        return out

    def press(self, ref, text=None, enter=False, role=None, confirmed=False):
        item = self.target(ref, role, text)
        n = str(item['n'])
        if text is not None:
            self.check_value(item, text, confirmed)
        if text is None and not confirmed and DESTRUCTIVE_RE.search(item['name']):
            raise Refused(f'{item["role"]} {item["name"]!r} can delete data or spend money. Tell the person what it '
                          'does and what would be lost; press again with --confirmed only after they confirm.')
        if enter and not confirmed:
            submits = self.m.js(DEEP + NAMES + r"""const e = byRef(arguments[0]);
              return e && e.form ? [...e.form.querySelectorAll('button,input[type=submit]')]
                .filter(b => b.type === 'submit').map(nameOf) : [];""", n)
            bad = [x for x in submits if DESTRUCTIVE_RE.search(x)]
            if bad:
                raise Refused(f'Enter submits a form whose button is {bad[0]!r}; tell the person what it does '
                              'and repeat with --confirmed only after they confirm.')
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        eid = self.element(n)
        note = ''
        if text is not None:
            got, want = self.set_value(item, text)
            if squeeze(got) != squeeze(want):
                raise RuntimeError(f'field {n} now holds {got!r}, not {want!r} (autocomplete or a mask rewrote it)')
            note = f'{item["role"]} {n} {item["name"]!r} = {got!r} (read back)\n'
        else:
            self.click(eid)
            note = f'pressed {n} {item["role"]} {item["name"]!r}\n'
        if enter:
            self.m.cmd('WebDriver:ElementSendKeys', {'id': eid, 'text': KEYS['enter']})
        return note + self.changes(before, url_before, lines)

    def active_editable(self):
        found = self.m.js(DEEP + r"""
          let a = document.activeElement;
          while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
          if (!a || !(a.matches('input,textarea,[contenteditable=""],[contenteditable=true]') || a.isContentEditable)) return null;
          return a;""")
        return found[ELEM] if found else None

    def type(self, text, editor=False, clear=False):
        if PRIVATE_USE.search(text):
            raise Refused('text holds WebDriver key codes (U+E000-U+F8FF); send keys with `key`')
        self.guard_focused_secret()
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        if editor:
            self.type_editor(text, clear)
        else:
            eid = self.active_editable()
            if not eid:
                raise Stale('nothing focused takes text; `press` a field first (or `press N --text T`)')
            if clear:
                self.m.cmd('WebDriver:ElementClear', {'id': eid})
            self.m.cmd('WebDriver:ElementSendKeys', {'id': eid, 'text': text})
        return f'typed {len(text)} chars\n' + self.changes(before, url_before, lines)

    def type_editor(self, text, clear):
        """Code editors (Monaco, Ace, CodeMirror) ignore field filling and mangle
        typed brackets (auto-close), so paste through the agent desktop's own
        clipboard, which is never the person's (certs bin/web)."""
        ed = self.m.js(DEEP + r"""
          const a = document.activeElement;
          const t = deepAll('.monaco-editor textarea, .ace_text-input, .cm-content, [contenteditable="true"]')[0]
            || (a && a.matches('textarea,input,[contenteditable="true"]') ? a : deepAll('textarea')[0]);
          if (t) t.focus();
          return t || null;""")
        if not ed:
            raise Stale('no code editor or text field in this frame (check `browser frames`)')
        if not self.m.js('return document.hasFocus()'):
            box = self.m.js("const e = arguments[0]; return e.closest('.monaco-editor,.ace_editor,.cm-editor') || e;", ed)
            try:
                self.m.cmd('WebDriver:ElementClick', {'id': box[ELEM]})
            except RuntimeError:
                pass
            self.m.js('arguments[0].focus()', ed)
        self.chord([CTRL, 'a' if clear else END])
        self.request('clip', ['set', '--', text if clear else '\n' + text])
        self.chord([CTRL, 'v'])
        time.sleep(.4)

    def focused(self):
        return self.m.js(DEEP + NAMES + 'const a = focused(); return a ? {secret: isSecret(a), name: nameOf(a)} : null;')

    def guard_focused_secret(self):
        f = self.focused()
        if f and f['secret'] and os.environ.get('AGENT_DESK_SECRET_FIELDS') != 'allow':
            raise Refused(f'the focused field {f["name"]!r} takes a secret; never type one. '
                          'Ask the person (`agent-desk ask`) to type it under Take control.')

    def chord(self, keys):
        acts = [{'type': 'keyDown', 'value': k} for k in keys] + [{'type': 'keyUp', 'value': k} for k in reversed(keys)]
        self.m.cmd('WebDriver:PerformActions', {'actions': [{'type': 'key', 'id': 'kb', 'actions': acts}]})
        self.m.cmd('WebDriver:ReleaseActions')

    def keys(self, combos, confirmed=False):
        chords = []
        for combo in combos:
            parts = [p for p in re.split(r'\+(?=.)', combo) if p]
            if not parts:
                raise Usage(f'empty key combo {combo!r}')
            keys = []
            for p in parts:
                k = KEYS.get(p.lower(), p if len(p) == 1 else None)
                if k is None:
                    raise Usage(f'unknown key {p!r} in {combo!r}')
                keys.append(k.lower() if len(k) == 1 and len(parts) > 1 else k)
            mods = set(keys[:-1])
            if (keys[-1] == 'v' and mods & {CTRL, META}) or (keys[-1] == INSERT and SHIFT in mods):
                raise Refused('paste is refused: type the text (`browser type`) instead')
            chords.append(keys)
        modifiers = {CTRL, META, KEYS['alt']}
        plain = [k for k in chords if not set(k[:-1]) & modifiers]
        if any(len(k[-1]) == 1 and k[-1] != ' ' for k in plain):
            self.guard_focused_secret()  # typing characters one key at a time is still typing
        if not confirmed and any(k[-1] in (KEYS['enter'], KEYS['return'], ' ') for k in plain):
            f = self.focused()
            if f and DESTRUCTIVE_RE.search(f['name']):
                raise Refused(f'Enter/Space would activate {f["name"]!r}, which can delete data or spend money; '
                              'repeat with --confirmed only after the person confirms.')
        before, url_before, lines = self.snapshot(), self.url() or '', self.page_lines()
        for keys in chords:
            self.chord(keys)
            time.sleep(.05)
        return f'sent {" ".join(combos)}\n' + self.changes(before, url_before, lines)

    def download(self, ref, timeout, confirmed):
        DOWNLOADS.mkdir(parents=True, exist_ok=True)
        before = {p.name for p in DOWNLOADS.iterdir()}
        self.press(ref, confirmed=confirmed)
        deadline, last = time.monotonic() + timeout, None
        while time.monotonic() < deadline:
            fresh = [p for p in DOWNLOADS.iterdir() if p.name not in before]  # only this download's files
            done = [p for p in fresh if not p.name.endswith('.part')]
            try:
                size = [(p.name, p.stat().st_size) for p in done]
            except FileNotFoundError:  # renamed from .part between listing and stat
                size = None
            if done and size and size == last and not any(p.name.endswith('.part') for p in fresh):
                return '\n'.join(f'saved {DOWNLOADS / n} ({b} bytes)' for n, b in size)
            last = size
            time.sleep(.5)
        raise RuntimeError(f'no finished download in {DOWNLOADS} within {timeout:g} s')

    def enter_frame(self):
        """Back into the frame path `frame N/M` chose, from the top document."""
        for i in self.state.get('frame') or []:
            frames = self.m.js("return [...document.querySelectorAll('iframe')]")
            if i >= len(frames):  # the page changed under the saved frame path
                self.top()
                break
            self.m.cmd('WebDriver:SwitchToFrame', {'element': frames[i][ELEM]})

    def window(self):
        """This browser's window on the desktop: its app id, narrowed by the
        page title when several windows share it. Call from the top frame."""
        app = Path(self.info.get('binary') or 'firefox').name.split('-')[0]
        mine = [w for w in self.request('windows')['windows']
                if w['appId'].lower().split('-')[0] == app and w.get('mapped', True)]
        if len(mine) > 1:
            title = self.m.cmd('WebDriver:GetTitle')
            mine = [w for w in mine if title and w['title'].startswith(title)] or mine
        if len(mine) != 1:
            raise Stale(f'{len(mine)} {app} windows match; close the others or use one browser')
        return mine[0]

    def viewport(self, size):
        """Size the page's CSS viewport by floating the window at the size that
        gives it: the window is the viewport plus Firefox's own chrome, measured
        as (window size sent) - (viewport it gave), because outerWidth/Height
        include the client-side shadow. Chrome-scope emulation (DPR, touch)
        would need MOZ_REMOTE_ALLOW_SYSTEM_ACCESS, which lets any local process
        on the Marionette port run code as the user, so it isn't used."""
        status = self.request('status')
        screen = [int(status.get('width') or 1920), int(status.get('height') or 1200)]
        self.m.cmd('WebDriver:SwitchToFrame', {'id': None})  # measure the page, not a chosen frame
        try:
            win = self.window()
            inner = lambda: self.m.js('return [innerWidth, innerHeight]')  # noqa: E731
            if size is None:
                self.request('geometry', [str(win['id']), '0', '0', str(screen[0]), str(screen[1])])
                self.state.pop('viewport', None)
                time.sleep(.5)
                return 'viewport reset: window fills the screen (still floating), page {}x{}'.format(*inner())
            want, sent, got = list(size), [win['width'], win['height']], inner()
            for _ in range(4):
                if got == want:
                    break
                ww, wh = (max(1, s + w - g) for s, w, g in zip(sent, want, got))
                if [ww, wh] == sent:  # the window can't get there (minimum size)
                    break
                self.request('geometry', [str(win['id']), str(max(0, (screen[0] - ww) // 2)),
                                          str(max(0, (screen[1] - wh) // 2)), str(ww), str(wh)])
                sent, before, end = [ww, wh], got, time.monotonic() + 3
                while time.monotonic() < end and (got := inner()) == before:
                    time.sleep(.1)
                time.sleep(.2)  # a second configure can follow the first
                got = inner()
        finally:
            self.enter_frame()
        if got != want:
            self.state.pop('viewport', None)
            hint = '' if not want[0] < 500 <= got[0] else \
                ' Chromium windows stop at 500 px; use Firefox for narrower viewports.' \
                if self.info.get('engine') == 'chromium' else \
                ' If this Firefox started before agent-desk wrote its userChrome.css, `browser stop` and `browser start`.'
            raise RuntimeError(f'asked for {want[0]}x{want[1]}, the page got {got[0]}x{got[1]}: the window '
                               f'would not take that size (page zoom, or a minimum size).{hint}')
        self.state['viewport'] = want
        return f'viewport {got[0]}x{got[1]} (window floated; `viewport reset` to fill the screen)\n' + self.in_view()

    def shot(self, full, out, control=None, sel=None):
        params = {'full': full, 'hash': False}
        if control is not None or sel is not None:  # one element, cropped by Marionette
            if sel is not None:
                found = self.m.js(DEEP + 'return deepAll(arguments[0])[0] || null;', sel)
                if not found:
                    raise Stale(f'no element matches {sel!r} in this frame')
                eid = found[ELEM]
            else:
                eid = self.element(self.resolve(control)['n'])
            size = self.m.js('arguments[0].scrollIntoView({block: "center"});'
                             'const r = arguments[0].getBoundingClientRect(); return [r.width, r.height];', {ELEM: eid})
            if size[0] < 1 or size[1] < 1:
                raise Stale(f'{control or sel!r} has no size on screen (hidden?)')
            params = {'id': eid, 'full': False, 'hash': False, 'scroll': True}
        data = base64.b64decode(self.m.cmd('WebDriver:TakeScreenshot', params))
        path = Path(out).expanduser().absolute() if out else self.runtime / f'browser-shot-{int(time.time() * 1000)}.png'
        path.write_bytes(data)
        w, h = struct.unpack('>II', data[16:24])
        if 'id' in params and (w + 1 < size[0] or h + 1 < size[1]):  # Marionette crops to the viewport
            return f'{path} {w}x{h} (clipped to the viewport: the element is {size[0]:.0f}x{size[1]:.0f}; ' \
                   'try `viewport` taller or `shot --full`)'
        return f'{path} {w}x{h}'

    def responsive(self, out, widths, height, full, force):
        """Screenshot each width and name what makes the page scroll sideways.
        The viewport goes back to what it was (or fills the screen) after.
        Exit 1 when any width overflows."""
        out = Path(out).expanduser().absolute()
        if out.exists() and (not out.is_dir() or any(out.iterdir())) and not force:
            raise Usage(f'{out} exists and is not an empty directory (--force writes into it)')
        out.mkdir(parents=True, exist_ok=True, mode=0o700)
        before = self.state.get('viewport')
        rows = []
        try:
            for w in widths:
                try:
                    self.viewport((w, height))
                except RuntimeError as error:  # one width the window can't take: say so, keep going
                    rows.append({'w': w, 'h': height, 'error': str(error).split(':')[0]})
                    continue
                self.settle(3)
                self.m.cmd('WebDriver:SwitchToFrame', {'id': None})
                try:
                    probe = self.m.js(OVERFLOW_JS)
                    path = out / f'{w}.png'
                    self.shot(full, path)
                    path.chmod(0o600)  # page content can be personal
                finally:
                    self.enter_frame()
                rows.append({'w': w, 'h': height, 'shot': str(path), **probe})
        finally:
            try:
                self.viewport(tuple(before) if before else None)
            except RuntimeError:
                pass  # the sweep's own result matters more; `viewport` shows where it ended
        text = format_responsive(rows)
        if any(r.get('over') or r.get('error') for r in rows):
            print(text, flush=True)
            n = sum(1 for r in rows if r.get('over'))
            raise RuntimeError(f'{n} of {len(rows)} widths overflow' if n else 'a width could not be set')
        return text

    def a11y(self, tab, contrast, limit, sel):
        """Static audit plus an optional Tab walk; exit 1 on any finding."""
        got = self.m.js(A11Y_JS, contrast, sel, 400)
        if got.get('error'):
            raise Stale(got['error'])
        order = []
        if tab:
            # Start the walk where a fresh page starts it: from a throwaway first
            # element with tabindex 1, the lowest positive, so the walk visits
            # positive tabindex stops first as the browser would, then the rest.
            # (Starting from a tabindex 0 or -1 point skips the positive ones.)
            self.m.js("""const t = document.createElement('span'); t.tabIndex = 1;
                t.setAttribute('data-agent-start', ''); t.style.cssText = 'position:fixed;top:0;left:0;width:1px;height:1px';
                document.body.prepend(t); t.focus();""")
            try:
                for i in range(tab):
                    self.chord([KEYS['tab']])
                    if i == 0:
                        self.m.js("document.querySelectorAll('[data-agent-start]').forEach(e => e.remove())")
                    time.sleep(.05)
                    order.append(self.m.js(FOCUS_JS))
            finally:
                self.m.js("document.querySelectorAll('[data-agent-start]').forEach(e => e.remove());"
                          "for (const e of document.querySelectorAll('[data-agent-focus]')) e.removeAttribute('data-agent-focus');")
        text = format_a11y(got['findings'], order, limit, got.get('unknown', 0), got.get('full'))
        if got['findings'] or any(f and (not f['ring'] or not f['shown']) for f in order) or tab_stuck(order):
            print(text, flush=True)
            raise RuntimeError('accessibility findings')
        return text

    def signin(self, url, message):
        """Hand the window to the person for a sign-in. Google and Cloudflare
        refuse sign-in while Marionette runs (navigator.webdriver is true), so
        the same profile restarts without it, the person signs in under Take
        control, and it restarts with Marionette on the page. The session
        cookies stay in the profile."""
        self.stop()
        self.start(plain=True, url=url)
        failure = answer = None
        try:  # Take control only: View would return at once and end the sign-in
            answer = self.ask(message or f'Please sign in at {url}, then press Resume', wait=True, control_only=True)
        except (OSError, RuntimeError) as error:
            failure = error
        try:  # back under Marionette even if the request was dismissed
            self.stop()
            self.start(url=url)
        except (OSError, RuntimeError) as error:
            raise RuntimeError(f'{failure or answer}; the browser is still running without Marionette ({error}). '
                               'After Resume: `agent-desk browser start`')
        if failure:
            raise failure
        self.connect()
        self.settle()
        return f'{answer}; back under Marionette at {self.url()}\n' + self.in_view()


# With an @ in it, `x:y@host` is a sign-in unless x is one of these.
KNOWN_SCHEMES = {'http', 'https', 'file', 'about', 'data', 'javascript', 'mailto', 'view-source', 'blob',
                 'moz-extension', 'chrome-extension', 'chrome', 'resource', 'ftp', 'ws', 'wss', 'tel', 'sms'}


def page_label(url):
    """host/path of a URL for the history: no scheme, query or fragment
    (tokens live there)."""
    if not url:
        return ''
    if url.startswith('file:'):
        return Path(urllib.parse.unquote(urllib.parse.urlsplit(url).path)).name
    parts = urllib.parse.urlsplit(url)
    return (parts.netloc + parts.path.rstrip('/'))[:60]


def describe(verb, args, url):
    """One line for the person watching the history: what the agent did and
    where, from the command line alone. Never typed text, field values,
    script source or a query string."""
    args = list(args)
    flags = {a for a in args if a.startswith('--')}
    words = [a for i, a in enumerate(args) if not a.startswith('--') and
             not (i and args[i - 1] in ('--text', '--role', '--port', '--limit', '--timeout', '--out', '--sel',
                                        '--control', '--json', '--profile', '--binary', '--extension', '--find', '--url',
                                        '--gone', '--match', '--widths', '--height', '--tab'))]
    on = f' on {page_label(url)}' if page_label(url) else ''
    first = (words[0][:40] if words else '')
    text = {
        'open': lambda: f'Opened {page_label(normalize_url(words[0])) if words else "a page"}',
        'press': lambda: (f"Filled '{first}'" if '--text' in flags else f"Pressed '{first}'") + on,
        'fill': lambda: 'Filled ' + ', '.join(f"'{w.split('=', 1)[0][:30]}'" for w in words[:6]) + on,
        'type': lambda: 'Typed into the page' + on,
        'key': lambda: 'Pressed ' + ' '.join(w[:20] for w in words[:4]) + on,
        'upload': lambda: f'Attached {len(words) - (0 if "--sel" in args else 1)} file(s)' + on,
        'hover': lambda: f"Hovered '{first}'" + on,
        'drag': lambda: f"Dragged '{first}' onto '{words[1][:40] if len(words) > 1 else ''}'" + on,
        'wait': lambda: 'Waited for the page' + on,
        'read': lambda: 'Read the page' + on,
        'controls': lambda: 'Listed the controls' + on,
        'shot': lambda: 'Took a page screenshot' + on,
        'report': lambda: 'Wrote a QA report' + on,
        'responsive': lambda: 'Checked the layout at several widths' + on,
        'a11y': lambda: 'Audited accessibility' + on,
        'links': lambda: ('Checked links' if '--check' in flags else 'Listed links') + on,
        'console': lambda: 'Read the page console' + on,
        'net': lambda: 'Read the page requests' + on,
        'storage': lambda: ('Cleared stored site data' if words[:1] == ['clear'] else 'Listed stored site data') + on,
        'viewport': lambda: 'Reset the viewport' if first == 'reset' else f'Set the viewport to {first}' if first
        else 'Read the viewport size',
        'js': lambda: 'Ran a page script' + on,
        'start': lambda: 'Started the browser' + (' with an extension' if '--extension' in flags else ''),
        'extensions': lambda: 'Listed the browser extensions',
        'stop': lambda: 'Stopped the browser',
    }.get(verb)
    return re.sub(r'\s+', ' ', text() if text else f'Used the browser ({verb})')[:100]


def normalize_url(raw):
    """What a person typing into the address bar means: a scheme is kept, a
    path is a file, a local, single-label or private host is plain http (dev
    servers, routers), anything else https. `host:port` is not a scheme."""
    raw = raw.strip()
    if not raw:
        raise Usage('open needs a URL')
    if raw.startswith(('/', '~', './', '../')) or raw in ('.', '..'):
        path, sep, rest = raw, '', ''
        if not Path(raw).expanduser().exists() and re.search(r'[?#]', raw):  # /a.html#part
            path, sep, rest = re.split(r'([?#])', raw, maxsplit=1)
        return Path(path).expanduser().absolute().as_uri() + sep + rest
    authority = re.match(r'^[^/?#]*', raw)[0]
    scheme = re.match(r'^([a-z][a-z0-9+.-]*):', raw, re.I)
    if scheme and not re.match(r'^[^:]*:\d+([/?#]|$)', raw) and \
            ('@' not in authority or scheme[1].lower() in KNOWN_SCHEMES):
        return raw  # a scheme: not host:port, not user:pass@host
    host = re.match(r'^(\[[^\]]*\]|[^:]*)', authority.rpartition('@')[2])[1].lower()
    local = host in ('localhost', '[::1]') or '.' not in host and not host.startswith('[') or \
        host.endswith(('.localhost', '.local', '.lan', '.home.arpa', '.internal')) or \
        re.fullmatch(r'(127|10)(\.\d{1,3}){3}|192\.168(\.\d{1,3}){2}|172\.(1[6-9]|2\d|3[01])(\.\d{1,3}){2}|'
                     r'169\.254(\.\d{1,3}){2}|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])(\.\d{1,3}){2}|0\.0\.0\.0', host)
    return ('http://' if local else 'https://') + raw


CHECKED_JS = "const e = byRef(arguments[0]); return !!(e && (e.checked || e.getAttribute('aria-checked') === 'true'));"
ON_OFF = {'on': True, 'true': True, 'yes': True, 'checked': True, '1': True,
          'off': False, 'false': False, 'no': False, 'unchecked': False, '0': False}


HTML5_DRAG_JS = r"""
const src = arguments[0].closest('[draggable="true"]'), dst = arguments[1];
if (!src) return null;
const dt = new DataTransfer();
const at = (e) => { const r = e.getBoundingClientRect(); return {clientX: r.x + r.width / 2, clientY: r.y + r.height / 2}; };
const fire = (e, type) => e.dispatchEvent(new DragEvent(type, {bubbles: true, cancelable: true, composed: true,
                                                               dataTransfer: dt, ...at(e)}));
fire(src, 'dragstart');
fire(dst, 'dragenter');
const accepted = !fire(dst, 'dragover');  // a drop target cancels dragover
if (accepted) fire(dst, 'drop');
fire(src, 'dragend');
return accepted;
"""


STORAGE_KINDS = {'--cookies': 'cookies', '--local': 'local', '--session': 'session', '--idb': 'idb'}


def parse_storage(args):
    """[] or ['list'] lists; ['clear', kinds…] clears those (none named: all).
    Returns (kinds to clear or None, confirmed)."""
    args = list(args)
    confirmed = take(args, '--confirmed')
    if args in ([], ['list']):
        return None, confirmed
    if args[0] != 'clear' or any(a not in STORAGE_KINDS for a in args[1:]):
        raise Usage('storage [list] | storage clear [--cookies] [--local] [--session] [--idb] --confirmed')
    return {STORAGE_KINDS[a] for a in args[1:]} or set(STORAGE_KINDS.values()), confirmed


A11Y_RULES = ('lang', 'title', 'no-name', 'label', 'img-alt', 'contrast', 'heading-skip', 'dup-id',
              'tabindex', 'hidden-focusable')


def tab_stuck(order):
    """Tab presses that left focus where it was (a trap), by position."""
    return [i for i in range(1, len(order)) if order[i] and order[i - 1] and order[i]['id'] == order[i - 1]['id']]


def format_a11y(findings, order=(), limit=50, unknown=0, full=False):
    """Findings grouped by rule, then the Tab order with its flags."""
    counts = {}
    for f in findings:
        counts[f['rule']] = counts.get(f['rule'], 0) + 1
    rank = {r: i for i, r in enumerate(A11Y_RULES)}
    rows = sorted(findings, key=lambda f: rank.get(f['rule'], 99))
    head = (f"{len(findings)}{'+' if full else ''} findings: " + ', '.join(
        f'{r} {counts[r]}' for r in sorted(counts, key=lambda r: rank.get(r, 99)))) if findings else 'no static findings'
    lines = [head] + [f"{f['rule']:16} {squeeze(f['where'])}  {squeeze(f['detail'])}" for f in rows[:limit]]
    if len(rows) > limit:
        lines.append(f'… {len(rows) - limit} more (--limit N)')
    if unknown:
        lines.append(f'(contrast not judged for {unknown} text element(s) over an image, gradient or unparsed colour)')
    if order:
        stuck = set(tab_stuck(order))
        lines += ['', 'Tab order:']
        for i, f in enumerate(order):
            if not f:
                lines.append(f'{i + 1:3} (focus left the page)')
                continue
            flags = [x for x, bad in (('no focus ring', not f['ring']), ('hidden', not f['shown']),
                                      ('stuck', i in stuck)) if bad]
            lines.append(f"{i + 1:3} {f['role']} '{squeeze(f['name'])}'" + (f"  ⚠ {', '.join(flags)}" if flags else ''))
    return '\n'.join(lines)


RESPONSIVE_WIDTHS = (360, 390, 768, 1024, 1440)


def parse_widths(text):
    """'360,390,768' -> [360, 390, 768]: 100..8000, duplicates dropped, at most 8."""
    out = []
    for part in (text or '').split(','):
        if not part.strip().isdigit() or not 100 <= int(part) <= 8000:
            raise Usage(f'--widths takes CSS widths 100..8000 separated by commas, not {part.strip()!r}')
        if int(part) not in out:
            out.append(int(part))
    if len(out) > 8:
        raise Usage('--widths: at most 8')
    return out


def format_responsive(rows):
    lines = []
    for r in rows:
        size = f"{r['w']}x{r['h']}"
        if r.get('error'):
            lines.append(f'{size} not set: {r["error"]}')
        elif r.get('over'):
            what = '; '.join(f"{squeeze(i['path'])} ({i['width']}px)" for i in r.get('items') or []) or \
                'no single element found (margins or transforms?)'
            lines.append(f"{size} overflow +{r['over']}px: {what}  {r['shot']}")
        else:
            lines.append(f"{size} ok{' (overflow hidden by html/body)' if r.get('hidden') else ''}  {r['shot']}")
    return '\n'.join(lines)


def render_report(url, title, shot, errors, dead, fresh, bad=()):
    """report.md: verdict on line 3, then what failed, then the files."""
    verdict = 'PASS' if not errors and not dead else \
        f'FAIL: {len(errors)} page errors, {len(dead)} dead references'
    lines = [f'# {title or "(untitled)"}', f'<{url}>', verdict, '', '## Page errors']
    lines += [f"- {e.get('kind')}: {e.get('msg', '')}" + (f" ({e['src']})" if e.get('src') else '')
              for e in errors] or ['(none)']
    if fresh:
        lines.append('(recording started with this report: errors before it were not seen)')
    lines += ['', '## Dead references'] + ([f'- {st} {i["kind"]} {i["url"]}' + (f' "{i["text"]}"' if i['text'] else '')
                                            for st, i in dead] or ['(none)'])
    if bad:  # listed, not counted: an app can expect a 401 or 404
        lines += ['', '## Failed requests (not in the verdict)'] + [f'- {net_line(e)}' for e in bad]
    lines += ['', '## Files', f'- page.png ({shot})', '- console.txt, net.txt, links.txt, controls.txt, page.txt']
    return '\n'.join(lines)


def format_console(entries, limit=50):
    """Entries in time order, a run of the same message folded into ×N."""
    rows, last = [], None
    for e in sorted(entries, key=lambda e: e.get('t', 0)):
        key = (e.get('kind'), e.get('msg'), e.get('src'))
        if key == last:
            rows[-1][1] += 1
            continue
        last = key
        rows.append([f"{e.get('kind', '?'):9} {e.get('msg', '')}" + (f"  ({e['src']})" if e.get('src') else ''), 1])
    if not rows:
        return 'no errors or warnings'
    out = [r + (f'  ×{n}' if n > 1 else '') for r, n in rows]
    return '\n'.join(out[-limit:]) + (f'\n… {len(out) - limit} earlier (--limit N)' if len(out) > limit else '')


def failed_request(e):
    st = e.get('status')
    return isinstance(st, int) and (st == 0 or st >= 400)


def net_line(e):
    st = e.get('status')
    size = e.get('size')
    meta = ', '.join(x for x in (e.get('type') or '', f'{size} B' if isinstance(size, int) else '') if x)
    return (f"{squeeze(str(e.get('method', '?'))):6} {'ERR' if st == 0 else st} {e.get('ms', '?')}ms "
            f"{squeeze(str(e.get('url', '')))}" + (f' ({squeeze(meta)})' if meta else '')
            + (f" — {squeeze(str(e['error']))}" if e.get('error') else ''))


def format_net(entries, here='', limit=50, failed=False, match=None, body=False):
    """Requests in time order; other pages of the site named in brackets."""
    rows = []
    for e in sorted(entries, key=lambda e: e.get('t', 0)):
        if failed and not failed_request(e):
            continue
        if match and match not in (e.get('url') or ''):
            continue
        line = net_line(e)
        if e.get('page') and here and e['page'] != here:
            line = f"[{e['page'].split('/', 3)[-1] or '/'}] {line}"
        if body and e.get('body'):
            line += '\n    ' + ' '.join(e['body'].split())[:300]
        rows.append(line)
    if not rows:
        return 'no failed requests' if failed else 'no requests'
    return '\n'.join(rows[-limit:]) + (f'\n… {len(rows) - limit} earlier (--limit N)' if len(rows) > limit else '')


def http_status(url, timeout):
    """Status of a URL on another host (only with `links --check --external`)."""
    for method in ('HEAD', 'GET'):
        req = urllib.request.Request(url, method=method, headers={'User-Agent': 'Mozilla/5.0 (link check)'})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.status
        except urllib.error.HTTPError as e:
            if method == 'HEAD' and e.code in (403, 405, 501):
                continue
            return e.code
        except (OSError, ValueError) as e:
            return 'timeout' if 'timed out' in str(e) else 'error'
    return 'error'


def upload_files(paths, cwd, home):
    """The files to send (symlinks resolved: what was checked is what is sent)
    and those that need --confirmed: outside /tmp, ~/Downloads/agent-desk and
    a working directory inside home or /tmp (not home itself), or with a dot
    component (.ssh, .env). Only fixed places count, never ones the caller's
    environment names (TMPDIR=/ would open everything)."""
    files = []
    for p in paths:
        if re.search(r'[\r\n]', p) or PRIVATE_USE.search(p):  # Marionette splits on newlines
            raise Usage(f'refusing a path with a newline or key code: {p!r}')
        f = Path(p).expanduser().absolute().resolve()
        if not f.is_file():
            raise Usage(f'not a file: {p}')
        files.append(f)
    cwd, home = cwd.resolve(), home.resolve()
    roots = [Path('/tmp'), DOWNLOADS.resolve()]
    if cwd != home and (cwd.is_relative_to(home) or cwd.is_relative_to('/tmp')):
        roots.append(cwd)
    outside = [f for f in files if any(part.startswith('.') for part in f.parts)
               or not any(f.is_relative_to(r) for r in roots)]
    return files, outside


def drag_steps(src, dst):
    """Press on the source, leave it in small moves (pages start a drag after
    a few pixels), travel to the target, let go there."""
    move = lambda origin, x=0, y=0, ms=0: {'type': 'pointerMove', 'origin': origin, 'x': x, 'y': y, 'duration': ms}  # noqa: E731
    return [move(src), {'type': 'pointerDown', 'button': 0}, move(src, 5, 5, 50), move(src, 12, 12, 50),
            move(dst, 0, 0, 250), move(dst, 1, 1, 50), {'type': 'pointerUp', 'button': 0}]


def parse_fill(args):
    """`NAME=VALUE …` (split at the first =) or `--json FILE|-` holding an
    object, into [(ref, value)] in order."""
    src = take(args, '--json', True)
    if src is not None:
        if args:
            raise Usage('fill takes either NAME=VALUE pairs or --json, not both')
        try:
            data = json.loads(sys.stdin.read() if src == '-' else Path(src).read_text())
        except (OSError, ValueError) as error:
            raise Usage(f'--json: {error}') from None
        if not isinstance(data, dict):
            raise Usage('--json needs an object of {"field": "value"}')
        if any(not isinstance(v, (str, int, float, bool)) for v in data.values()):
            raise Usage('--json values must be strings, numbers or true/false (true/false only for check boxes)')
        pairs = [(str(k), ('on' if v else 'off') if isinstance(v, bool) else str(v)) for k, v in data.items()]
    else:
        if not args or any('=' not in a for a in args):
            raise Usage('fill N|NAME=VALUE … | fill --json FILE|-')
        pairs = [tuple(a.split('=', 1)) for a in args]
    names = [k.strip() for k, _ in pairs]
    if not all(names) or len(set(n.casefold() for n in names)) != len(names):
        raise Usage('fill: every field needs a name, and each only once')
    return [(k, v) for k, (_, v) in zip(names, pairs)]


def strip(url):
    return url.split('#')[0]


def page_key(url):
    """scheme://host/path, as the page hook records `page` (no query, no fragment)."""
    parts = urllib.parse.urlsplit(url)
    return f'{parts.scheme}://{parts.netloc}{parts.path}'


def squeeze(s):
    return re.sub(r'\s+', ' ', s or '').strip()


def fmt(i, marks=False):
    mark = {'above': '^', 'below': 'v'}.get(i['view'], ' ') if marks else ''
    s = f"{i['n']}{mark} {i['role']} {i['name']!r}"
    if i['value']:
        s += f" = {i['value']!r}"
    if i['states']:
        s += ' [' + ','.join(i['states']) + ']'
    row = squeeze(i.get('row', '').replace(i['name'], '')) if i.get('dup') else ''
    if row:
        s += f" in {row!r}"
    return s


def controls(b, all_, find, role, limit):
    items = list(b.snapshot().values())
    names = {}
    for i in items:
        names[i['name']] = names.get(i['name'], 0) + 1
    for i in items:
        i['dup'] = names[i['name']] > 1
    if find:
        items = [i for i in items if find.casefold() in (i['name'] + ' ' + i['value'] + ' ' + i['row']).casefold()]
    if role:
        items = [i for i in items if i['role'] == role]
    if not (all_ or find or role):
        items = [i for i in items if i['view'] == 'in']
    lines = [fmt(i, marks=bool(all_ or find or role)) for i in items[:limit]]
    if len(items) > limit:
        lines.append(f'… {len(items) - limit} more (--limit N)')
    return '\n'.join(lines) or '(no controls; try --all, `read`, or `frames` for an iframe)'


HELP = """usage: agent-desk browser VERB …   (a GUI Firefox on the agent desktop, driven over Marionette)
  start [--profile DIR] [--binary firefox|zen-browser|chromium] [--extension DIR]… [--plain] [URL]
                                       chromium: driven through chromedriver; --extension loads an unpacked one
  extensions                           (chromium) loaded extensions: id, name, popup/options/worker pages
  stop | status
  open URL [--new-tab]                 go there (localhost:3000, /path, example.com); lists controls
  controls [--all] [--find T] [--role R] [--limit N]
  press N|NAME [--text T] [--enter] [--role R] [--confirmed]
  fill N|NAME=VALUE … | --json FILE|- [--confirmed]  several fields, all checked before any is typed; read back
                                       (check boxes: on/off; <select>: option text). Submit with press
  report DIR [--no-links] [--force]    QA evidence folder: screenshot, console, links, controls, text, report.md
  a11y [--tab N] [--no-contrast] [--sel CSS] [--limit N]   static audit (names, labels, alt, contrast,
                                       headings, ids, tabindex) + Tab order with focus-ring check; exit 1 on findings
  responsive DIR [--widths 360,390,…] [--height 900] [--full] [--force]   a shot per width and what
                                       overflows sideways (exit 1 if any width does)
                                       (exit 1 on page errors or dead references)
  console [--keep] [--limit N]         page errors, rejections, failed loads, console.error/warn since the
                                       last read (recorded from the first browser command on the page)
  net [--failed] [--match TEXT] [--body] [--keep] [--limit N]   fetch/XHR since the last read: method,
                                       status, ms, path; --body: start of each failed response
  links [--check [--external]] [--limit N]   the page's links/images/styles/scripts; --check: dead ones
                                       (exit 1), same site only unless --external
  storage [list] | storage clear [--cookies --local --session --idb] --confirmed
                                       this origin's stored state, names only; clear for a clean test run
  hover N|NAME [--role R]              menus and tooltips that open on hover
  drag FROM TO [--confirmed]           pointer drag between two controls (sliders, sortables, drop zones)
  upload N|NAME|--sel CSS PATH… [--confirmed]   files into a file input (no native dialog)
  type TEXT [--clear] [--editor]       into the focused field (--editor: Monaco/Ace/CodeMirror)
  key COMBO… [--confirmed]             Enter Tab Escape ctrl+a shift+Tab …
  read [--limit CHARS]                 the page's text
  scroll [down|up [PAGES]|top|bottom] [--control N|NAME]   the page, or the list that control is in; says how far
  scroll --to TEXT                     bring the first visible match into view
  wait [--text T] [--gone T] [--control NAME] [--url PART] [--sel CSS] [--timeout S]
                                       until all hold (default 10 s); exit 3 on timeout
  viewport [WxH|reset]                 page size in CSS px (390x844 phone); no WxH: show it
  back | forward | reload
  tabs | tab N | close [N]
  frames | frame N|N/M|top
  dialog accept|dismiss [--text T]
  download N|NAME [--timeout S] [--confirmed]   saves to ~/Downloads/agent-desk
  shot [--full|--control N|--sel CSS] [--out PATH]   page or one element; works while covered
  signin URL [MESSAGE]                 hand the window to the person to sign in
  js 'return …'                        setup and assertions only: it bypasses every guard
Exit: 0 done, 1 failed, 2 bad arguments, 3 not found/stale/ambiguous, 4 refused by a guard."""


def take(args, flag, value=False):
    if flag not in args:
        return None if value else False
    i = args.index(flag)
    if value:
        if i + 1 >= len(args):
            raise Usage(f'{flag} needs a value')
        v = args[i + 1]
        del args[i:i + 2]
        return v
    del args[i]
    return True


def run(argv, runtime, request, ask):
    if not argv or argv[0] in ('-h', '--help', 'help'):
        print(HELP)
        return 0
    verb, args = argv[0], list(argv[1:])
    port = take(args, '--port', True)
    b = Browser(runtime, request, ask, port)
    if verb == 'status':
        if not b.running():
            print('stopped')
        else:
            print(f"running pid {b.info['pid']} port {b.port} profile {b.info['profile']}" +
                  (' (plain: no Marionette)' if b.info.get('plain') else ''))
        return 0
    # The supervisor refuses while the person has control (paused) or another
    # agent holds the claim, as it does for every input command.
    request('browser', [verb, describe(verb, args, b.state.get('url'))])
    if verb == 'start':
        profile, binary, plain = take(args, '--profile', True), take(args, '--binary', True), take(args, '--plain')
        extensions = []
        while (e := take(args, '--extension', True)) is not None:
            extensions.append(e)
        print(b.start(profile, binary, plain, args[0] if args else 'about:blank', extensions))
        return 0
    if verb == 'stop':
        print(b.stop())
        return 0
    if verb == 'signin':
        if not args:
            raise Usage('signin URL [MESSAGE]')
        try:
            print(b.signin(args[0], ' '.join(args[1:])))
        finally:
            b.close()
        return 0
    b.connect()
    try:
        if verb not in ('console', 'net'):
            b.hook()  # errors and requests this verb causes are recorded
        try:
            out = dispatch(b, verb, args)
        finally:
            if verb not in ('console', 'net'):
                b.hook()  # and in the page it led to
        if out:
            print(out)
    finally:
        b.close()
    return 0


def dispatch(b, verb, args):
    m = b.m
    if verb == 'open':
        if not args:
            raise Usage('open URL [--new-tab]')
        if take(args, '--new-tab'):
            h = m.cmd('WebDriver:NewWindow', {'type': 'tab'})
            b.state['handle'] = h['handle'] if isinstance(h, dict) else h
            m.cmd('WebDriver:SwitchToWindow', {'handle': b.state['handle']})
        url = normalize_url(args[0])
        if url.startswith('chrome-extension://') and isinstance(m, ChromeDriver):
            raise Usage('chromedriver cannot drive chrome-extension:// pages (it hides those tabs). Test the '
                        "extension's effect on web pages here; `browser extensions` lists its pages.")
        b.top()
        m.cmd('WebDriver:Navigate', {'url': url})
        b.settle(12)
        return f"{b.url()} | {m.cmd('WebDriver:GetTitle')}\n" + b.in_view()
    if verb == 'controls':
        limit = int(take(args, '--limit', True) or 60)
        return controls(b, take(args, '--all'), take(args, '--find', True), take(args, '--role', True), limit)
    if verb == 'press':
        text = take(args, '--text', True)
        if text == '-':
            text = sys.stdin.read()
        enter, confirmed, role = take(args, '--enter'), take(args, '--confirmed'), take(args, '--role', True)
        if len(args) != 1:
            raise Usage('press N|NAME [--text T] [--enter] [--role R] [--confirmed]')
        return b.press(args[0], text, enter, role, confirmed)
    if verb == 'upload':
        sel, confirmed = take(args, '--sel', True), take(args, '--confirmed')
        if (sel is None and len(args) < 2) or (sel is not None and not args):
            raise Usage('upload N|NAME PATH… | upload --sel CSS PATH…  [--confirmed]')
        ref, paths = (None, args) if sel is not None else (args[0], args[1:])
        return b.upload(ref, sel, paths, confirmed)
    if verb == 'extensions':
        if b.info.get('engine') != 'chromium':
            raise Usage('extensions: only for a Chromium started with `browser start --binary chromium`')
        return b.extensions()
    if verb == 'a11y':
        contrast, sel = not take(args, '--no-contrast'), take(args, '--sel', True)
        try:
            tab = int(take(args, '--tab', True) or 0)
            limit = int(take(args, '--limit', True) or 50)
        except ValueError:
            raise Usage('--tab and --limit take counts') from None
        if args or not 0 <= tab <= 200 or limit < 1:
            raise Usage('a11y [--tab N (0..200)] [--no-contrast] [--sel CSS] [--limit N]')
        return b.a11y(tab, contrast, limit, sel)
    if verb == 'responsive':
        widths = parse_widths(take(args, '--widths', True) or ','.join(map(str, RESPONSIVE_WIDTHS)))
        height, full, force = take(args, '--height', True) or '900', take(args, '--full'), take(args, '--force')
        if len(args) != 1 or not height.isdigit() or not 100 <= int(height) <= 8000:
            raise Usage('responsive DIR [--widths 360,390,768,1024,1440] [--height 900] [--full] [--force]')
        return b.responsive(args[0], widths, int(height), full, force)
    if verb == 'report':
        no_links, force = take(args, '--no-links'), take(args, '--force')
        if len(args) != 1:
            raise Usage('report DIR [--no-links] [--force]')
        return b.report(args[0], not no_links, force)
    if verb == 'console':
        keep = take(args, '--keep')
        try:
            limit = int(take(args, '--limit', True) or 50)
        except ValueError:
            raise Usage('--limit takes a count') from None
        if args:
            raise Usage('console [--keep] [--limit N]')
        return b.console(keep, limit)
    if verb == 'net':
        keep, failed, body, match = take(args, '--keep'), take(args, '--failed'), take(args, '--body'), \
            take(args, '--match', True)
        try:
            limit = int(take(args, '--limit', True) or 50)
        except ValueError:
            raise Usage('--limit takes a count') from None
        if args or limit < 1:
            raise Usage('net [--keep] [--failed] [--match TEXT] [--body] [--limit N]')
        return b.net(keep, limit, failed, match, body)
    if verb == 'links':
        check, external = take(args, '--check'), take(args, '--external')
        try:
            limit = int(take(args, '--limit', True) or 200)
            timeout = float(take(args, '--timeout', True) or 8)
        except ValueError:
            raise Usage('--limit takes a count, --timeout seconds') from None
        if args or limit < 1 or not 0 < timeout <= 60 or (external and not check):
            raise Usage('links [--check [--external]] [--limit N] [--timeout S]')
        return b.links(check, external, limit, timeout)
    if verb == 'storage':
        return b.storage(*parse_storage(args))
    if verb == 'hover':
        role = take(args, '--role', True)
        if len(args) != 1:
            raise Usage('hover N|NAME [--role R]')
        return b.hover(args[0], role)
    if verb == 'drag':
        confirmed = take(args, '--confirmed')
        if len(args) != 2:
            raise Usage('drag FROM TO [--confirmed]   (control numbers or names)')
        return b.drag(args[0], args[1], confirmed)
    if verb == 'fill':
        confirmed = take(args, '--confirmed')
        return b.fill(parse_fill(args), confirmed)
    if verb == 'type':
        editor, clear = take(args, '--editor'), take(args, '--clear')
        if len(args) != 1:
            raise Usage('type TEXT (quote it) [--clear] [--editor]')
        return b.type(args[0], editor, clear)
    if verb == 'key':
        confirmed = take(args, '--confirmed')
        if not args:
            raise Usage('key COMBO… [--confirmed]')
        return b.keys(args, confirmed)
    if verb == 'read':
        limit = int(take(args, '--limit', True) or 4000)
        text = m.js(TEXT_JS)
        return text[:limit] + (f'\n…[{len(text) - limit} more chars: read --limit N]' if len(text) > limit else '')
    if verb == 'scroll':
        to, control = take(args, '--to', True), take(args, '--control', True)
        where, pages = args[0] if args else 'down', args[1] if len(args) > 1 else '1'
        if len(args) > 2 or where not in ('down', 'up', 'top', 'bottom') or not re.fullmatch(r'[1-9]\d{0,2}', pages) or \
                (len(args) == 2 and where in ('top', 'bottom')) or \
                (to is not None and (args or control is not None or not to.strip())):
            raise Usage('scroll [down|up [PAGES]|top|bottom] [--control N|NAME] | scroll --to TEXT')
        return b.scroll_to(to) if to is not None else b.scroll(where, int(pages), control)
    if verb in ('back', 'forward', 'reload'):
        b.top()
        m.cmd({'back': 'WebDriver:Back', 'forward': 'WebDriver:Forward', 'reload': 'WebDriver:Refresh'}[verb])
        b.settle(12)
        return f"{b.url()} | {m.cmd('WebDriver:GetTitle')}\n" + b.in_view()
    if verb == 'tabs':
        out = []
        for i, h in enumerate(b.handles):
            try:
                m.cmd('WebDriver:SwitchToWindow', {'handle': h})
                out.append(f"{i}{'*' if h == b.state.get('handle') else ' '} {m.cmd('WebDriver:GetTitle')[:60]} | "
                           f"{m.cmd('WebDriver:GetCurrentURL')[:90]}")
            except RuntimeError:
                out.append(f'{i}  (privileged tab)')
        if b.state.get('handle') in b.handles:
            m.cmd('WebDriver:SwitchToWindow', {'handle': b.state['handle']})
        return '\n'.join(out)
    if verb == 'tab':
        if len(args) != 1 or not args[0].isdigit() or int(args[0]) >= len(b.handles):
            raise Usage(f'tab N (0..{len(b.handles) - 1})')
        b.state['handle'], b.state['frame'] = b.handles[int(args[0])], None
        m.cmd('WebDriver:SwitchToWindow', {'handle': b.state['handle']})
        return f"tab {args[0]}: {b.url() or '(privileged page)'}\n" + (b.in_view() if b.url() else '')
    if verb == 'close':
        i = int(args[0]) if args and args[0].isdigit() else b.handles.index(b.state['handle'])
        if i >= len(b.handles):
            raise Usage(f'close N (0..{len(b.handles) - 1})')
        if len(b.handles) < 2:
            raise Usage('refusing to close the last tab')
        m.cmd('WebDriver:SwitchToWindow', {'handle': b.handles[i]})
        left = m.cmd('WebDriver:CloseWindow')
        b.state['handle'] = b.state['handle'] if b.state.get('handle') in left else left[-1]
        b.state['frame'] = None
        m.cmd('WebDriver:SwitchToWindow', {'handle': b.state['handle']})
        return f'closed tab {i}; {len(left)} left'
    if verb == 'frames':
        frames = m.js("return [...document.querySelectorAll('iframe')].map(f => f.src || '(srcdoc)')")
        return '\n'.join(f'{i} {s[:100]}' for i, s in enumerate(frames)) or '(no iframes)'
    if verb == 'frame':
        if len(args) != 1:
            raise Usage('frame N|N/M|top')
        path = None if args[0] == 'top' else args[0].split('/')
        if path and not all(i.isdigit() for i in path):
            raise Usage('frame N|N/M|top (indexes from `frames`)')
        b.state['frame'] = path and [int(i) for i in path]
        return f'later commands work in frame {args[0]}'
    if verb == 'dialog':
        text = take(args, '--text', True)
        if args not in (['accept'], ['dismiss']):
            raise Usage('dialog accept|dismiss [--text T]')
        shown = b.dialog()
        if shown is None:
            raise Stale('no dialog is open')
        if text is not None:
            m.cmd('WebDriver:SendAlertText', {'text': text})
        m.cmd('WebDriver:AcceptAlert' if args[0] == 'accept' else 'WebDriver:DismissAlert')
        b.settle()
        return f'{args[0]}ed {shown!r}\n' + b.in_view()
    if verb == 'download':
        timeout, confirmed = float(take(args, '--timeout', True) or 60), take(args, '--confirmed')
        if len(args) != 1:
            raise Usage('download N|NAME [--timeout S]')
        return b.download(args[0], timeout, confirmed)
    if verb == 'wait':
        conds = {k: take(args, '--' + k, True) for k in ('text', 'gone', 'control', 'url', 'sel')}
        timeout = take(args, '--timeout', True)
        try:
            timeout = float(timeout) if timeout is not None else 10.0
        except ValueError:
            raise Usage('--timeout takes seconds') from None
        if args or all(v is None for v in conds.values()) or '' in conds.values() or not 0 < timeout <= 300:
            raise Usage('wait [--text T] [--gone T] [--control NAME] [--url PART] [--sel CSS] [--timeout S≤300]')
        return b.wait(timeout=timeout, **conds)
    if verb == 'viewport':
        if args == ['reset']:
            return b.viewport(None)
        if not args:
            v = b.state.get('viewport')
            got = m.js('return [innerWidth, innerHeight, devicePixelRatio]')
            return f'page {got[0]}x{got[1]} @{got[2]:g}x' + (f' (set to {v[0]}x{v[1]})' if v else '')
        size = re.fullmatch(r'(\d{2,5})x(\d{2,5})', args[0]) if len(args) == 1 else None
        if not size or not (100 <= int(size[1]) <= 8000 and 100 <= int(size[2]) <= 8000):
            raise Usage('viewport [WxH|reset]  (CSS px, 100..8000; e.g. 390x844 for a phone)')
        return b.viewport((int(size[1]), int(size[2])))
    if verb == 'shot':
        full, out = take(args, '--full'), take(args, '--out', True)
        control, sel = take(args, '--control', True), take(args, '--sel', True)
        if args or (control is not None and sel is not None) or (full and (control or sel) is not None):
            raise Usage('shot [--full | --control N|NAME | --sel CSS] [--out PATH]')
        return b.shot(full, out, control, sel)
    if verb == 'js':
        if len(args) != 1:
            raise Usage("js 'return …'")
        return json.dumps(m.js(args[0]), ensure_ascii=False)[:4000]
    raise Usage(f'unknown verb {verb!r}; see `agent-desk browser --help`')


def main(argv, runtime, request, ask):
    """Returns the exit status; prints the reason for a failure on stderr."""
    import sys
    try:
        return run(argv, runtime, request, ask)
    except (Usage, Stale, Refused) as error:
        print(f'agent-desk browser: {error}', file=sys.stderr)
        return error.code
    except ConnectionRefusedError:
        print('agent-desk browser: no browser listening; run `agent-desk browser start`', file=sys.stderr)
        return 1
    except (OSError, RuntimeError, ValueError, KeyError, IndexError) as error:
        if 'unexpected alert open' in str(error):
            error = 'a dialog is open; read it and answer with `browser dialog accept|dismiss [--text T]`'
        print(f'agent-desk browser: {error}', file=sys.stderr)
        return 1


def _standalone():
    """Entry point when `agent-desk browser` runs this file: the supervisor's
    control socket for requests, `agent-desk ask` for the user."""
    import subprocess
    import sys

    base = os.environ.get('AGENT_DESK_RUNTIME')
    runtime = (Path(base).expanduser().absolute() if base else
               Path(os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')) / 'agent-desk')
    exe = os.environ.get('AGENT_DESK_EXE', 'agent-desk')

    try:
        cwd = os.getcwd()
    except OSError:  # deleted under us; the supervisor picks a real one
        cwd = None

    def request(command, args=()):
        claim = os.environ.get('AGENT_DESK_CLAIM')
        try:
            return request_with(command, args, claim)
        except RuntimeError as error:
            # A supervisor from before sessions compares the whole variable: offer it each token.
            if ',' not in (claim or '') or 'claimed by ' not in str(error):
                raise
            for one in claim.split(','):
                with contextlib.suppress(RuntimeError):
                    return request_with(command, args, one)
            raise

    def request_with(command, args, claim):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(90)
            sock.connect(str(runtime / 'control.sock'))
            sock.sendall(json.dumps({'command': command, 'args': list(args),
                                     'claim': claim, 'cwd': cwd}).encode() + b'\n')
            data = bytearray()
            while b'\n' not in data:
                block = sock.recv(65536)
                if not block:
                    raise RuntimeError('session closed the connection')
                data.extend(block)
                if len(data) > 1024 * 1024:
                    raise RuntimeError('session response exceeds limit')
        result = json.loads(data.split(b'\n', 1)[0])
        if not result.get('ok'):
            raise RuntimeError(result.get('error', 'session request failed'))
        return result

    def ask(message, wait=False, control_only=False):
        argv = [exe, 'ask', message] + (['--wait'] if wait else []) + (['--control-only'] if control_only else [])
        out = subprocess.run(argv, capture_output=True, text=True)
        if out.returncode:
            raise RuntimeError(out.stderr.strip().removeprefix('agent-desk: ') or 'ask failed')
        return out.stdout.strip()

    sys.exit(main(sys.argv[1:], runtime, request, ask))


if __name__ == '__main__':
    _standalone()
