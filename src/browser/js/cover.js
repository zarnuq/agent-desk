// Where a real click on a control lands when WebDriver refuses to click it:
// {on: element, x, y} (from its middle: chromedriver's viewport origin ignores
// frames) if what is there is the control's own (a label, a widget's container),
// else {why} naming the other thing that covers it.
const e = arguments[0];
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
const inside = (x, y) => { for (; x; x = up(x)) if (x === y) return true; return false; };
const hitAt = (x, y) => { let h = document.elementFromPoint(x, y);
  for (let r; h && (r = rootOf(h));) { const d = r.elementFromPoint(x, y); if (!d || d === h) break; h = d; }
  return h; };
const middle = (x) => {  // WebDriver's: of the first box's visible part
  const r = x.getClientRects()[0];
  if (!r) return null;
  const x0 = Math.max(0, r.left), x1 = Math.min(innerWidth, r.right), y0 = Math.max(0, r.top), y1 = Math.min(innerHeight, r.bottom);
  return x1 > x0 && y1 > y0 ? [Math.floor((x0 + x1) / 2), Math.floor((y0 + y1) / 2)] : null;
};
const place = () => {
  const now = () => { const p = middle(e); return [p, p && hitAt(...p)]; }, first = now();
  if (first[1] && inside(first[1], e)) return first;
  e.scrollIntoView({block: 'center', behavior: 'instant'});
  return now();
};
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
const text = squeeze(c.getAttribute('aria-label') || textOf(c) || c.title).slice(0, 60);
return {why: me + ' is covered by ' + c.tagName.toLowerCase() + (c.id ? '#' + c.id : [...c.classList].slice(0, 2).map(k => '.' + k).join(''))
  + (text ? " '" + text + "'" : '') + '; deal with that first'};
