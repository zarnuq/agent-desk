// Accessible-ish role and name, secret fields, the focused element. One copy,
// shared by the listing and by the type/key guards.
const SECRET_SRC = "(^|[^a-z0-9])(pass(word|code|phrase)?|pwd|pin|otp|one ?time|2fa|totp|cvv|cvc|csc|card ?(number|no)|cc ?(num|csc|exp)|ssn|security ?code)([^a-z0-9]|$)";

const squeeze = (s) => (s || '').replace(/\s+/g, ' ').trim();
const roleOf = (e) => {
  const r = (e.getAttribute('role') || '').split(' ')[0];
  if (r) return {checkbox: 'check box', radio: 'radio button', menuitem: 'menu item', combobox: 'combo box',
                 textbox: 'entry', searchbox: 'entry', spinbutton: 'spin button', option: 'list item',
                 tab: 'page tab'}[r] || r;
  const t = e.tagName;
  if (t === 'A') return 'link';
  if (t === 'BUTTON' || t === 'SUMMARY') return 'button';
  if (t === 'SELECT') return e.multiple ? 'list box' : 'combo box';
  if (t === 'TEXTAREA' || e.isContentEditable) return 'entry';
  if (t === 'INPUT') return {checkbox: 'check box', radio: 'radio button', range: 'slider', number: 'spin button',
    submit: 'button', button: 'button', reset: 'button', image: 'button', file: 'file chooser',
    password: 'password text'}[e.type] || 'entry';
  return 'clickable';
};
const nameOf = (e) => {
  const by = e.getAttribute('aria-labelledby');
  if (by) { const t = squeeze(by.split(/\s+/).map(id => (document.getElementById(id) || {}).innerText || '').join(' ')); if (t) return t; }
  const aria = squeeze(e.getAttribute('aria-label')); if (aria) return aria;
  if (e.labels && e.labels.length) { const t = squeeze([...e.labels].map(l => l.innerText).join(' ')); if (t) return t; }
  if (e.tagName === 'INPUT' && /^(submit|button|reset)$/.test(e.type)) return squeeze(e.value);
  if (!/^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName) && !e.isContentEditable) { const t = squeeze(e.innerText); if (t) return t; }
  const img = e.querySelector && e.querySelector('img[alt]'); if (img && squeeze(img.alt)) return squeeze(img.alt);
  return squeeze(e.title || e.placeholder || e.getAttribute('name') || '');
};
const secretRe = new RegExp(SECRET_SRC, 'i');
const words = (t) => (t || '').replace(/([a-z])([A-Z])/g, '$1 $2').replace(/[_.\-]/g, ' ');
// Fields only: a link named "Forgot password?" is not a secret field.
const isSecret = (e) => (/^(INPUT|TEXTAREA)$/.test(e.tagName) || e.isContentEditable) && (e.type === 'password'
  || /cc-|password|one-time-code/.test(e.getAttribute('autocomplete') || '')
  || secretRe.test(words([e.getAttribute('name'), e.id, e.getAttribute('aria-label'), e.placeholder, nameOf(e)].join(' '))));
const focused = () => { let a = document.activeElement;
  while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
  return a && a !== document.body && a !== document.documentElement ? a : null; };
