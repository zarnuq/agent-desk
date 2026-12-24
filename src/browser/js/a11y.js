// A static accessibility audit of the current frame (or one subtree): the
// checks that need no assistive technology to judge. Contrast composites the
// text's background up the ancestors; text over an image or gradient can't be
// judged and is counted as unknown.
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
