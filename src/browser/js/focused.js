// The focused control, looked for inside frames too: keys go there whichever frame commands work in.
// {frame: true} for one of another origin, which can't be looked into.
let a = focused(), frame = false;
while (a && /^I?FRAME$/.test(a.tagName)) {
  let d = null;
  try { d = a.contentDocument; } catch (e) {}
  if (!d) { frame = true; break; }
  const inner = d.activeElement;
  a = inner && inner !== d.body && inner !== d.documentElement ? inner : null;
}
if (!a) return null;
if (frame) return {frame, name: squeeze(a.title || a.name || a.src).slice(0, 80)};
const submit = submitOf(a);
return {frame, name: nameOf(a), role: roleOf(a), n: a.getAttribute('data-agent-ref'), secret: isSecret(a), submit: submit && nameOf(submit)};
