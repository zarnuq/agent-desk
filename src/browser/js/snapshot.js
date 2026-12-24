// Every visible control in the current frame, numbered. A control keeps its
// number while it stays in the DOM; a new one takes the next number from a
// counter that only grows (kept by the caller across pages), so a number never
// comes to mean a different control.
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
  // The browser's own "Please fill out this field" bubble is not in the page: say it here.
  if (e.matches(':user-invalid')) states.push('invalid: ' + squeeze(e.validationMessage).slice(0, 80));
  else if (e.getAttribute('aria-invalid') === 'true') states.push('invalid');
  const row = e.parentElement && e.parentElement.closest('tr,[role=row],li,[role=listitem],article,fieldset');
  out.push({n: +n, role, name: nameOf(e).slice(0, 100), value: String(value).slice(0, 80), states,
            view: r.bottom < 0 ? 'above' : r.top > innerHeight ? 'below' : 'in',
            row: row ? squeeze(row.innerText).split(' ').slice(0, 6).join(' ').slice(0, 40) : ''});
  if (out.length >= 600) break;
}
return {items: out, next};
