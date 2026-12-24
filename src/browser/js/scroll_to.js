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
