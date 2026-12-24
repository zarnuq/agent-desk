// The element focus is on, for the Tab walk: what it is and whether focus is
// drawn (an outline or a box-shadow; a page that marks focus some other way
// reads as not drawn).
const e = focused();
if (!e) return null;
const r = e.getBoundingClientRect(), st = getComputedStyle(e);
const ring = (st.outlineStyle !== 'none' && parseFloat(st.outlineWidth) > 0) || (st.boxShadow && st.boxShadow !== 'none');
let id = e.getAttribute('data-agent-focus');
if (!id) { id = String(Math.random()).slice(2, 10); e.setAttribute('data-agent-focus', id); }
return {id, role: roleOf(e), name: nameOf(e).slice(0, 60), ring: !!ring,
        shown: r.width >= 1 && r.height >= 1 && st.visibility !== 'hidden' && !e.closest('[aria-hidden=true]'),
        tag: e.tagName.toLowerCase()};
