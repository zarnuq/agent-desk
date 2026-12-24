// Picks the option of a <select> that TEXT names. One that takes several: comma-separated, and exactly
// those stay chosen ('' for none).
const e = byRef(arguments[0]), dry = arguments[2], opts = [...e.options];
const find = (text) => {
  const want = text.toLowerCase().trim();
  let hit = opts.filter(o => o.text.trim().toLowerCase() === want);
  if (!hit.length && want) hit = opts.filter(o => o.text.toLowerCase().includes(want) || o.value.toLowerCase() === want);
  return hit;
};
const shown = (os) => os.map(o => o.text.trim()).slice(0, 20);
let parts = [arguments[1]];
if (e.multiple && find(arguments[1]).length !== 1) parts = arguments[1].split(',').map(p => p.trim()).filter(Boolean);
const chosen = [];
for (const part of parts) {
  const hit = find(part);
  if (hit.length !== 1) return {error: (hit.length ? 'several options match' : 'no option matches') + ` '${part}'`,
                                options: shown(hit.length ? hit : opts)};
  if (hit[0].disabled || (hit[0].parentElement.tagName === 'OPTGROUP' && hit[0].parentElement.disabled))
    return {error: `the option is disabled: '${part}'`, options: shown(opts.filter(o => !o.disabled))};
  chosen.push(hit[0]);
}
if (!dry) {
  for (const o of opts) if (o.selected !== chosen.includes(o)) o.selected = chosen.includes(o);
  e.dispatchEvent(new Event('input', {bubbles: true}));
  e.dispatchEvent(new Event('change', {bubbles: true}));
}
return {chose: opts.filter(o => chosen.includes(o)).map(o => o.text.trim()).join(', ')};
