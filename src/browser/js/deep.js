// Pages built from web components keep their content in shadow roots, which querySelectorAll
// and innerText don't see (netacad). The recorder remembers the closed ones.
const rootOf = (e) => e.shadowRoot || (window.__agentDeskRoots && window.__agentDeskRoots.get(e)) || null;
const deepAll = (sel) => {
  const out = [];
  const visit = (root) => {
    for (const e of root.querySelectorAll('*')) {
      if (e.matches(sel)) out.push(e);
      const inner = rootOf(e);
      if (inner) visit(inner);
    }
  };
  visit(document);
  return out;
};
const byRef = (n) => deepAll(`[data-agent-ref="${n}"]`)[0] || null;
// An element's text without the options of a <select>, which Chromium counts and Firefox doesn't.
const textOf = (e) => [...e.querySelectorAll('select')].reduce((t, s) => s.innerText ? t.replace(s.innerText, () => ' ') : t, e.innerText || '');
