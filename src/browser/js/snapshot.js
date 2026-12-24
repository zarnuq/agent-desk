// Every visible control in the current frame, numbered. A control keeps its
// number while it stays in the DOM; a new one takes the next number from a
// counter that only grows (kept by the caller across pages), so a number never
// comes to mean a different control.
// Numbers already on the page win over the saved counter (a command killed after
// stamping never saved it), and a stamp a page cloned onto a copy is dropped, so
// two elements never share a number.
const MOST = 5000;
const all = deepAll('*');
let next = arguments[0];
const seen = new Set();
for (const e of all) {
  const n = e.getAttribute('data-agent-ref');
  if (n === null) continue;
  if (seen.has(n)) e.removeAttribute('data-agent-ref'); else { seen.add(n); next = Math.max(next, 1 + (+n || 0)); }
}
const SEL = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable]:not([contenteditable=false]),'
  + '[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],'
  + '[role=menuitemcheckbox],[role=menuitemradio],[role=option],[role=combobox],[role=textbox],'
  + '[role=searchbox],[role=slider],[role=spinbutton],[role=treeitem],[onclick]';
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
// A hand cursor of its own is how a page says that a plain <div> takes a click: its listener can't be seen.
const pointed = (e) => {
  const p = up(e);
  if (!p || e === document.body || getComputedStyle(e).cursor !== 'pointer' || getComputedStyle(p).cursor === 'pointer') return false;
  return !e.closest(SEL + ',label') && !e.querySelector(SEL) && !!squeeze(e.innerText || e.title || e.getAttribute('aria-label'));
};
// The part of the viewport an element's scrollers and clippers leave it, by its container.
const clips = new Map();
const VIEW = {left: 0, top: 0, right: innerWidth, bottom: innerHeight};
const within = (e, st) => st.position === 'fixed' ? VIEW : clipOf(st.position === 'absolute' ? e.offsetParent : up(e));
const clipOf = (e) => {
  if (!e || e === document.body || e === document.documentElement) return VIEW;
  let c = clips.get(e);
  if (!c) {
    const st = getComputedStyle(e);
    c = within(e, st);
    if (st.overflowX !== 'visible' || st.overflowY !== 'visible') {
      const r = e.getBoundingClientRect();
      c = {left: Math.max(c.left, r.left), top: Math.max(c.top, r.top), right: Math.min(c.right, r.right), bottom: Math.min(c.bottom, r.bottom)};
    }
    clips.set(e, c);
  }
  return c;
};
const rows = new Map();
const rowOf = (e) => {
  const row = e.parentElement && e.parentElement.closest('tr,[role=row],li,[role=listitem],article,fieldset');
  if (row && !rows.has(row)) rows.set(row, squeeze(textOf(row)).split(' ').slice(0, 6).join(' ').slice(0, 40));
  return row ? rows.get(row) : '';
};
const out = [];
let total = 0;
for (const e of all) {
  if (!e.matches(SEL) && !pointed(e)) continue;
  let r = e.getBoundingClientRect(), st = getComputedStyle(e), drawn = e;
  const unseen = () => r.width < 2 || r.height < 2 || st.visibility === 'hidden' || st.display === 'none';
  if (unseen() && /^(checkbox|radio)$/.test(e.type) && e.labels && e.labels.length) {  // drawn by its label
    drawn = e.labels[0]; r = drawn.getBoundingClientRect(); st = getComputedStyle(drawn);
  }
  // checkVisibility: what a closed <details> holds has a size.
  if (unseen() || (drawn.checkVisibility && !drawn.checkVisibility()) || e.closest('[aria-hidden=true]')) continue;
  if (++total > MOST) continue;
  let n = e.getAttribute('data-agent-ref');
  if (n === null) { n = String(next++); e.setAttribute('data-agent-ref', n); }
  const role = roleOf(e), name = nameOf(e), secret = isSecret(e), field = /^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName);
  let value = '';
  if (e.tagName === 'SELECT') value = squeeze([...e.selectedOptions].map(o => o.text).join(', '));
  else if (e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && /entry|spin|slider|password|combo/.test(role))) value = e.value;
  else if (!field && /slider|spin/.test(role)) value = e.getAttribute('aria-valuetext') || e.getAttribute('aria-valuenow') || '';
  else if (e.isContentEditable || role === 'combo box') { value = squeeze(e.innerText); if (value === name) value = ''; }
  if (secret && value) value = '••••';
  const states = [];
  if (e.checked || e.getAttribute('aria-checked') === 'true') states.push('checked');
  if (e.matches(':disabled') || e.closest('[aria-disabled=true],[inert]')) states.push('disabled');
  if (e.getAttribute('aria-expanded') === 'true') states.push('expanded');
  if (e.getAttribute('aria-selected') === 'true' || e.getAttribute('aria-pressed') === 'true') states.push('selected');
  if (e.readOnly || e.getAttribute('aria-readonly') === 'true') states.push('read-only');
  if (secret) states.push('secret');
  // The browser's own "Please fill out this field" bubble is not in the page: say it here.
  if (e.matches(':user-invalid')) states.push('invalid: ' + squeeze(e.validationMessage).slice(0, 80));
  else if (e.getAttribute('aria-invalid') === 'true') states.push('invalid');
  const c = within(drawn, st);
  out.push({n: +n, role, name: name.slice(0, 100), value: String(value).slice(0, 80), states, row: rowOf(e),
            view: r.bottom <= c.top ? 'above' : r.top >= c.bottom ? 'below' : r.right <= c.left ? 'left' : r.left >= c.right ? 'right' : 'in'});
}
return {items: out, next, total};
