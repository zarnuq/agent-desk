// Two halves with their own guards, so a page hooked by an older version
// still gets the request log. Returns [console fresh, net fresh, began before the page's own scripts].
// Nothing here may throw into page code or change what the page sees.
const KEY = '__agent_desk_console', NKEY = '__agent_desk_net';
const fresh = [false, false];
// As they are now: a page may change them later (Prototype.js gives arrays a toJSON).
const {parse, stringify} = JSON, now = Date.now, perf = performance;
// Entries go to sessionStorage, which outlives a reload; in a sandboxed frame there is none, so to this page.
const load = (key) => { try { const all = parse(sessionStorage.getItem(key) || '[]'); return Array.isArray(all) ? all : []; } catch (e) { return window[key] || []; } };
const save = (key, all, most) => {
  const last = all.slice(-most);
  last.toJSON = undefined;
  try { sessionStorage.setItem(key, stringify(last)); }
  catch (e) { try { Object.defineProperty(window, key, {value: last, configurable: true, writable: true}); } catch (e2) {} }
};
const page = () => location.protocol + '//' + location.host + location.pathname;  // no query: tokens live there
try { Object.defineProperty(window, '__agentDeskStore', {value: {load, save}}); } catch (e) {}  // for recorded.js
const text = (v) => {
  // duck-typed: the page's Error isn't this script's Error (instanceof fails across realms)
  try {
    if (v && typeof v === 'object' && typeof v.message === 'string' && 'name' in v) return v.name + ': ' + v.message;
    if (typeof v === 'string') return v;
    const s = stringify(v);
    return s === undefined ? String(v) : s;
  } catch (e) { try { return String(v); } catch (e2) { return '?'; } }
};
if (!window.__agentDeskConsole) {
  window.__agentDeskConsole = Date.now();
  fresh[0] = true;
  const push = (kind, msg, src) => {
    try {
      const b = load(KEY);
      b.push({t: now(), kind, msg: String(msg).slice(0, 500), src: src || '', page: page()});
      save(KEY, b, 100);
      if (kind === 'error' || kind === 'rejection') window.__agentDeskSeen.threw.push(b[b.length - 1].msg);
    } catch (e) {}
  };
  addEventListener('error', (e) => {
    const t = e.target;
    if (t && t !== window && t.tagName) push('load', 'failed to load ' + t.tagName.toLowerCase(), t.src || t.href || '');
    else push('error', e.error ? text(e.error) : e.message, (e.filename || '').split('/').pop() + (e.lineno ? ':' + e.lineno : ''));
  }, true);
  addEventListener('unhandledrejection', (e) => push('rejection', text(e.reason)));
  addEventListener('securitypolicyviolation', (e) => push('csp', e.effectiveDirective + ' blocked ' + (e.blockedURI || 'inline').split(/[?#]/)[0],
    (e.sourceFile || '').split(/[?#]/)[0].split('/').pop() + (e.lineNumber ? ':' + e.lineNumber : '')));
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
  const waiting = new Set();  // asked, not yet answered
  try { Object.defineProperty(window, '__agentDeskWaiting', {value: () => [...waiting].map(e => ({...e, ms: Math.round(perf.now() - e.t0), status: 'waiting'}))}); } catch (_) {}
  const npush = (e) => {
    try {
      waiting.delete(e);
      const b = load(NKEY);
      delete e.t0;
      e.page = page();
      b.push(e);
      save(NKEY, b, 200);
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
          t0 = e.t0 = perf.now();
          waiting.add(e);
        } catch (_) { e = null; }
        const p = ofetch.apply(window, arguments);  // `this` is undefined for a bare fetch(): Window only
        if (!e) return p;
        return p.then((r) => {
          try {
            waiting.delete(e);
            Object.assign(e, {t: now(), ms: Math.round(perf.now() - t0), status: r.status,
                              type: ctype(r.headers.get('content-type')), size: size(r.headers.get('content-length'))});
            if (r.type === 'opaque') e.status = 'opaque';
            else if (r.type === 'opaqueredirect') e.status = 'redirect';
            if (typeof e.status === 'number' && e.status >= 400) head(r).then((b) => { e.body = b; npush(e); }, () => npush(e));
            else npush(e);
          } catch (_) {}
          return r;
        }, (err) => {
          try {
            Object.assign(e, {t: now(), ms: Math.round(perf.now() - t0),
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
            const t0 = d.t0 = perf.now();
            waiting.add(d);
            stopped = (ev) => { d.stop = ev.type; };
            // Snapshot at readyState 4, before load/loadend: a page handler on
            // those can re-open the object (status back to 0) before ours runs.
            snap = () => {
              try {
                if (x.readyState !== 4 || d.status !== undefined) return;
                Object.assign(d, {t: now(), ms: Math.round(perf.now() - t0), status: x.status,
                                  type: ctype(x.getResponseHeader('content-type')),
                                  size: size(x.getResponseHeader('content-length'))});
                if (x.status >= 400 && (x.responseType === '' || x.responseType === 'text')) d.body = x.responseText.slice(0, 300);
              } catch (_) {}
            };
            ended = () => {
              try {
                x.removeEventListener('readystatechange', snap);
                if (d.status === undefined) Object.assign(d, {t: now(), ms: Math.round(perf.now() - t0), status: 0});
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
            waiting.delete(d);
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
if (!window.__agentDeskSeen) {
  // What an action set off that the page itself doesn't show; `changes` in page.rs clears and reads it.
  const seen = {invalid: [], submitted: false, printed: false, threw: []};
  try {
    Object.defineProperty(window, '__agentDeskSeen', {value: seen});
    // The browser fires invalid on each field it holds a form back for, and submit only when it lets it go.
    addEventListener('invalid', (e) => { if (!e.defaultPrevented) seen.invalid.push(e.target); }, true);
    addEventListener('submit', () => { seen.submitted = true; }, true);
    // The print dialog can't be worked from here, and Chromium's stops the whole page until it is closed.
    window.print = () => { seen.printed = true; dispatchEvent(new Event('beforeprint')); dispatchEvent(new Event('afterprint')); };
    // Closed shadow roots, for the listing alone: the page still can't reach them through the element.
    const attach = Element.prototype.attachShadow, roots = new WeakMap();
    Element.prototype.attachShadow = function attachShadow(init) {
      const root = attach.apply(this, arguments);
      if (root.mode === 'closed') roots.set(this, root);
      return root;
    };
    Object.defineProperty(window, '__agentDeskRoots', {value: roots});
  } catch (_) {}
}
return [...fresh, !!window.__agentDeskEarly];
