// The visible tables (and ARIA grids) as rows of cell text. A cell that spans is repeated, so
// every row has the same columns.
const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
const shown = (e) => e.getClientRects().length > 0;
const cell = (c) => {
  const held = [...c.querySelectorAll('input,select,textarea')].filter(shown).map(f => /^(checkbox|radio)$/.test(f.type) ? (f.checked ? 'x' : '-')
    : f.type === 'password' ? '••••' : f.tagName === 'SELECT' ? [...f.selectedOptions].map(o => o.text).join(', ') : f.value);
  const text = [...c.querySelectorAll('select')].reduce((t, s) => t.replace(s.innerText, ''), c.innerText || '');
  return clean([text, ...held].join(' ')) || clean([...c.querySelectorAll('img[alt]')].map(i => i.alt).join(' '));
};
const grid = (t) => {
  const rows = [], native = t.tagName === 'TABLE' && t.rows.length;
  const trs = native ? [...t.rows] : [...t.querySelectorAll('[role=row]')];
  const open = [];  // column -> {text, left}: a cell from a row above that reaches down
  for (const tr of trs.filter(shown)) {
    const row = [];
    let col = 0;
    const down = () => { while (open[col] && open[col].left > 0) { row[col] = open[col].text; open[col].left--; col++; } };
    for (const c of native ? tr.cells : tr.querySelectorAll('[role=cell],[role=gridcell],[role=columnheader],[role=rowheader]')) {
      if (!shown(c)) continue;
      down();
      const text = cell(c), tall = c.rowSpan === 0 ? 1e6 : c.rowSpan || +c.getAttribute('aria-rowspan') || 1;
      for (let i = Math.min(c.colSpan || +c.getAttribute('aria-colspan') || 1, 1000); i > 0; i--) {
        row[col] = text;
        open[col] = {text, left: tall - 1};
        col++;
      }
    }
    down();
    rows.push(Array.from(row, x => x || ''));
  }
  const wide = Math.max(0, ...rows.map(r => r.length));
  return rows.map(r => r.concat(Array(wide - r.length).fill('')));
};
const headings = deepAll('h1,h2,h3,h4,h5,h6,[role=heading]').filter(shown);
return deepAll('table,[role=table],[role=grid],[role=treegrid]')
  .filter(t => shown(t) && !/^(none|presentation)$/.test(t.getAttribute('role') || '')).map(t => {
    const by = document.getElementById((t.getAttribute('aria-labelledby') || '').split(' ')[0]);
    const above = headings.filter(h => h.compareDocumentPosition(t) & Node.DOCUMENT_POSITION_FOLLOWING).pop();
    return {name: clean((t.caption && t.caption.innerText) || t.getAttribute('aria-label') || (by && by.innerText)
      || (above && above.innerText)).slice(0, 80), rows: grid(t)};
  }).filter(t => t.rows.length);
