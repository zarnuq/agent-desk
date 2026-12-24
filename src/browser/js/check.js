// Same-origin status checks from inside the page, so its cookies and sign-in
// apply. HEAD first, then GET: some servers answer HEAD with an error; eight at a time. A page that HEAD
// calls gone stays gone when GET is only sent elsewhere (to a sign-in page, which exists).
const [urls, ms] = arguments;
const one = async (u) => {
  let first = 0;
  const get = (method, signal, credentials) =>  // the unwrapped fetch: link checks are not the page's traffic
    (window.__agentDeskRawFetch || window.fetch).call(window, u, {method, signal, credentials, redirect: 'follow', cache: 'no-store'});
  for (const method of ['HEAD', 'GET']) {
    const ctl = new AbortController(); const t = setTimeout(() => ctl.abort(), ms);
    try {
      // Without cookies first: asked with them, a 401 opens the browser's own sign-in box over the page.
      if (method === 'HEAD' && (await get(method, ctl.signal, 'omit')).status === 401) return 401;
      const r = await get(method, ctl.signal, 'same-origin');
      if (method === 'HEAD' && r.status >= 400 && r.status !== 429) { first = r.status; continue; }
      const gone = first === 404 || first === 410;
      return gone && r.redirected && r.url.split(/[?#]/)[0] !== u.split(/[?#]/)[0] ? first : r.status;
    } catch (err) { return ctl.signal.aborted ? 'timeout' : 'error'; } finally { clearTimeout(t); }
  }
};
const res = {}; let i = 0;
await Promise.all(Array.from({length: 8}, async () => { while (i < urls.length) { const u = urls[i++]; res[u] = await one(u); } }));
return res;
