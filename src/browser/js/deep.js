// Pages built from web components keep their content in open shadow roots,
// which querySelectorAll and innerText don't see (netacad).
const deepAll = (sel) => {
  const out = [];
  const visit = (root) => {
    for (const e of root.querySelectorAll('*')) {
      if (e.matches(sel)) out.push(e);
      if (e.shadowRoot) visit(e.shadowRoot);
    }
  };
  visit(document);
  return out;
};
const byRef = (n) => deepAll(`[data-agent-ref="${n}"]`)[0] || null;
