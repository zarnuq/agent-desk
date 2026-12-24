let t = document.body ? document.body.innerText : '';
if (t.trim().length < 200 && [...document.querySelectorAll('*')].some(e => e.shadowRoot)) {
  const txt = (n) => {
    if (n.nodeType === 3) return n.data;
    if (n.nodeType !== 1 && n.nodeType !== 11) return '';
    if (n.nodeType === 1) {
      if (/^(SCRIPT|STYLE|TEMPLATE|NOSCRIPT)$/.test(n.tagName)) return '';
      const st = getComputedStyle(n);
      if (st.display === 'none' || st.visibility === 'hidden') return '';
      if (n.tagName === 'SLOT') return n.assignedNodes().map(txt).join('');
      const inner = n.shadowRoot ? txt(n.shadowRoot) : [...n.childNodes].map(txt).join('');
      return /^(inline|contents)/.test(st.display) ? inner : '\n' + inner + '\n';
    }
    return [...n.childNodes].map(txt).join('');
  };
  t = txt(document.body);
}
return t.replace(/[ \t]+/g, ' ').replace(/\n\s*\n+/g, '\n').trim();
