// Sets an input whose keys depend on the browser and its language (dates, colours, sliders).
// {other: true} for a field that is typed into; {error} when it can't hold the text; else {value}.
const e = byRef(arguments[0]), dry = arguments[2];
let want = arguments[1].trim();
const EXAMPLE = {date: '2026-12-31', time: '14:30', month: '2026-12', week: '2026-W52', 'datetime-local': '2026-12-31T14:30'};
if (!e) return {error: 'is gone'};
if (!(e.tagName === 'TEXTAREA' || e.isContentEditable || (e.tagName === 'INPUT' && !/^(submit|button|reset|image)$/.test(e.type))))
  return {error: 'takes no typed text: press it and choose'};
if (e.tagName === 'INPUT' && /[\r\n]/.test(arguments[1])) return {error: 'takes one line: a line break in it would press Enter'};
if (e.tagName !== 'INPUT' || !(e.type in EXAMPLE || e.type === 'color' || e.type === 'range')) return {other: true};
const probe = document.createElement('input');
probe.type = e.type;
if (e.type === 'color') {
  if (!CSS.supports('color', want)) return {error: `takes a colour such as #3366ff, not '${want}'`};
  const c = document.createElement('canvas').getContext('2d');
  c.fillStyle = want;
  want = c.fillStyle;
} else if (e.type === 'range') {
  for (const a of ['min', 'max', 'step']) if (e.hasAttribute(a)) probe.setAttribute(a, e.getAttribute(a));
  probe.value = want;
  if (want === '' || isNaN(+want) || Math.abs(+probe.value - +want) > 1e-9)
    return {error: `takes ${e.min || 0} to ${e.max || 100}` + (e.step && e.step !== 'any' ? ` in steps of ${e.step}` : '') + `, not '${want}'`};
} else if (e.type === 'datetime-local') want = want.replace(/^(\S+) +(\S+)$/, '$1T$2');
probe.value = want;
if (want && !probe.value) return {error: `takes ${e.type} as ${EXAMPLE[e.type]}, not '${want}'`};
if (dry) return {value: probe.value};
e.focus();
// The prototype's setter: frameworks put their own on the element and would miss the change.
Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(e, probe.value);
e.dispatchEvent(new Event('input', {bubbles: true}));
e.dispatchEvent(new Event('change', {bubbles: true}));
return {value: probe.value};
