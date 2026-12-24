// Accessible-ish role and name, secret fields, the focused element. One copy,
// shared by the listing and by the type/key guards.
const SECRET_SRC = "(^|[^a-z0-9])(pass(word|wd|code|phrase|e)?|pwd?|pin|otp|one ?time|2fa|totp|cvv2?|cvc2?|csc|card ?(number|no)|cc ?(num|csc|exp)|ssn|security ?code"
  + "|passwort|kennwort|contrase\u00f1a|contrasena|senha|has\u0142o|heslo|wachtwoord|l\u00f6senord|salasana|adgangskode|passord)([^a-z0-9]|$)"
  + "|\u043f\u0430\u0440\u043e\u043b\u044c|\u5bc6\u7801|\u5bc6\u78bc|\u30d1\u30b9\u30ef\u30fc\u30c9|\ube44\ubc00\ubc88\ud638";

const squeeze = (s) => (s || '').replace(/\s+/g, ' ').trim();
// The roles a listing may name: the attribute is the page's own text, and one it made up says nothing.
const ROLES = {checkbox: 'check box', radio: 'radio button', menuitem: 'menu item', combobox: 'combo box', textbox: 'entry', searchbox: 'entry',
  spinbutton: 'spin button', option: 'list item', tab: 'page tab', listbox: 'list box', menuitemcheckbox: 'menu item', menuitemradio: 'menu item'};
for (const r of ['button', 'link', 'switch', 'slider', 'heading', 'img', 'cell', 'gridcell', 'row', 'treeitem', 'tree', 'grid', 'menu', 'region', 'dialog', 'group', 'tooltip'])
  ROLES[r] = r;
const roleOf = (e) => {
  const r = squeeze(e.getAttribute('role')).split(' ')[0].toLowerCase();
  if (Object.hasOwn(ROLES, r)) return ROLES[r];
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
  const by = e.getAttribute('aria-labelledby'), near = e.getRootNode();  // ids count within one shadow root
  if (by) { const t = squeeze(by.split(/\s+/).map(id => { const l = near.getElementById ? near.getElementById(id) : null; return l ? textOf(l) : ''; }).join(' ')); if (t) return t; }
  const aria = squeeze(e.getAttribute('aria-label')); if (aria) return aria;
  if (e.labels && e.labels.length) { const t = squeeze([...e.labels].map(textOf).join(' ')); if (t) return t; }
  if (e.tagName === 'INPUT' && /^(submit|button|reset)$/.test(e.type)) return squeeze(e.value) || {submit: 'Submit', reset: 'Reset'}[e.type] || '';
  if (!/^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName) && !e.isContentEditable) { const t = squeeze(textOf(e)); if (t) return t; }
  const img = e.type === 'image' ? e : e.querySelector('img[alt]'); if (img && squeeze(img.alt)) return squeeze(img.alt);
  const drawn = e.querySelector('svg title');
  return squeeze(e.title || e.placeholder || (drawn && drawn.textContent) || e.getAttribute('name') || '');
};
const secretRe = new RegExp(SECRET_SRC, 'i');
const words = (t) => (t || '').replace(/([a-z])([A-Z])/g, '$1 $2').replace(/[_.\-]/g, ' ');
// Fields only: a link named "Forgot password?" is not a secret field.
const isSecret = (e) => (/^(INPUT|TEXTAREA)$/.test(e.tagName) || e.isContentEditable) && (e.type === 'password'
  || /cc-|password|one-time-code/.test(e.getAttribute('autocomplete') || '')
  || secretRe.test(words([e.getAttribute('name'), e.id, e.getAttribute('aria-label'), e.placeholder, nameOf(e)].join(' '))));
const focused = () => { let a = document.activeElement;
  for (let r; a && (r = rootOf(a)) && r.activeElement;) a = r.activeElement;
  return a && a !== document.body && a !== document.documentElement ? a : null; };
// What Enter in this field would press: the form's first submit button, wherever it stands.
const submitOf = (e) => (e.form && e.tagName !== 'TEXTAREA' && [...e.form.elements].find(b => b.type === 'submit')) || null;
