// Same-origin status checks from inside the page, so its cookies and sign-in
// apply. HEAD first, then GET: some servers answer HEAD with an error; eight at a time.
const [urls, ms] = arguments;
const one = async (u) => {
  for (const method of ['HEAD', 'GET']) {
    const ctl = new AbortController(); const t = setTimeout(() => ctl.abort(), ms);
    try {
      // the unwrapped fetch: link checks are not the page's traffic
      const r = await (window.__agentDeskRawFetch || window.fetch).call(window, u, {method, signal: ctl.signal, redirect: 'follow', cache: 'no-store'});
      if (method === 'HEAD' && r.status >= 400 && r.status !== 429) continue;
      return r.status;
    } catch (err) { return ctl.signal.aborted ? 'timeout' : 'error'; } finally { clearTimeout(t); }
  }
};
const res = {}; let i = 0;
await Promise.all(Array.from({length: 8}, async () => { while (i < urls.length) { const u = urls[i++]; res[u] = await one(u); } }));
return res;
