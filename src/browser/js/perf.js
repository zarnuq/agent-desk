// What the browser measured while this page loaded. Entries the engine doesn't record are null.
const can = PerformanceObserver.supportedEntryTypes || [];
const seen = (type) => !can.includes(type) ? Promise.resolve(null) : new Promise(ok => {
  const o = new PerformanceObserver(l => { o.disconnect(); ok(l.getEntries()); });
  o.observe({type, buffered: true});
  setTimeout(() => { o.disconnect(); ok([]); }, 300);  // none happened
});
const short = (u) => { try { const x = new URL(u); return (x.origin === location.origin ? '' : x.origin) + x.pathname + (x.search ? '?…' : ''); }
  catch (_) { return String(u).slice(0, 80); } };
const nav = performance.getEntriesByType('navigation')[0] || {};
const files = performance.getEntriesByType('resource').map(r => ({url: short(r.name), kind: r.initiatorType || 'other',
  ms: Math.round(r.duration), bytes: r.transferSize || r.encodedBodySize || 0, blocking: r.renderBlockingStatus === 'blocking'}));
return Promise.all([seen('largest-contentful-paint'), seen('layout-shift'), seen('longtask')]).then(([lcp, shifts, tasks]) => {
  const big = lcp && lcp[lcp.length - 1], fcp = performance.getEntriesByName('first-contentful-paint')[0];
  const el = big && big.element;
  return {first: Math.round(nav.responseStart || 0), ready: Math.round(nav.domContentLoadedEventEnd || 0), load: Math.round(nav.loadEventEnd || 0),
    fcp: fcp ? Math.round(fcp.startTime) : null, lcp: big ? Math.round(big.startTime) : null,
    lcpOf: el ? el.tagName.toLowerCase() + (el.id ? '#' + el.id : '') + ' ' + ((el.alt || el.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 50)) : '',
    cls: shifts && shifts.filter(s => !s.hadRecentInput).reduce((a, s) => a + s.value, 0),
    long: tasks && [tasks.length, Math.round(tasks.reduce((a, t) => a + Math.max(0, t.duration - 50), 0))],
    page: nav.transferSize || nav.encodedBodySize || 0, files, nodes: document.querySelectorAll('*').length};
});
