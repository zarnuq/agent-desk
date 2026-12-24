// The page's text as a person sees it: innerText, with what shadow roots hold and without the options
// of closed drop-downs. Only what has one of those inside is walked.
const walked = new Set();
for (const e of deepAll('*')) if (rootOf(e) || e.tagName === 'SELECT' || e.tagName === 'SLOT')
  for (let x = e; x && !walked.has(x); x = x.parentElement || x.getRootNode().host) walked.add(x);
const text = (n) => {
  if (n.nodeType === 3) return /^pre|^break/.test(getComputedStyle(n.parentElement || n.getRootNode().host).whiteSpace) ? n.data : n.data.replace(/\s+/g, ' ');
  if (n.nodeType !== 1 || /^(SCRIPT|STYLE|TEMPLATE|NOSCRIPT|SELECT|TEXTAREA|IFRAME)$/.test(n.tagName)) return n.tagName === 'SELECT' ? ' ' : '';
  if (n.tagName === 'BR') return '\n';
  const st = getComputedStyle(n);
  if (st.display === 'none' || (n.checkVisibility && st.display !== 'contents' && !n.checkVisibility())) return '';
  let inner;
  if (!walked.has(n)) inner = st.visibility === 'hidden' ? '' : n.innerText || '';
  else {
    const held = n.tagName === 'SLOT' && n.assignedNodes().length ? n.assignedNodes() : (rootOf(n) || n).childNodes;
    inner = [...held].map(text).join('');
  }
  return st.display === 'table-cell' ? inner + '\t' : /^(inline|contents)/.test(st.display) ? inner : '\n' + inner + '\n';
};
const page = !document.body ? '' : walked.has(document.body) ? text(document.body) : document.body.innerText;
return page.replace(/[ \t\u00a0]+/g, ' ').replace(/\s*\n\s*/g, '\n').trim();
