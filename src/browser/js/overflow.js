// Horizontal overflow at the current width: how far the page scrolls
// sideways, and the outermost elements that stick out past the right edge.
// Not counted: anything inside a scroller or clipper (overflow-x other than
// visible, e.g. a wide table in its own scroll box), position: fixed (it never
// widens the page), and pages whose html/body hide horizontal overflow.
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
