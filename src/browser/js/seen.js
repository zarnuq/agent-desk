// What the last action set off that the page doesn't show, and then forgets it: fields the browser holds a form
// back for, a print() call, errors. With what is asked and not yet answered.
const s = window.__agentDeskSeen;
const wait = window.__agentDeskWaiting ? [...window.__agentDeskWaiting()] : [];
if (!s) return {invalid: [], threw: [], waiting: wait};
const out = {invalid: s.submitted ? [] : [...s.invalid].filter(e => e.isConnected && e.validity && !e.validity.valid)
  .map(e => ({n: e.getAttribute('data-agent-ref'), name: nameOf(e), why: squeeze(e.validationMessage)})), printed: s.printed, threw: [...s.threw], waiting: wait};
s.invalid = []; s.threw = []; s.submitted = s.printed = false;
return out;
