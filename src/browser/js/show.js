// Brings an element into view; true when something had to move for it. One that takes a click where it
// is stays there: a virtual list draws other rows after a scroll, under the same numbers.
const e = arguments[0], own = [e, ...(e.labels || [])];
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
const r = e.getClientRects()[0];
if (r) {
  const x0 = Math.max(0, r.left), x1 = Math.min(innerWidth, r.right), y0 = Math.max(0, r.top), y1 = Math.min(innerHeight, r.bottom);
  if (x1 > x0 && y1 > y0) {
    const at = [Math.floor((x0 + x1) / 2), Math.floor((y0 + y1) / 2)];
    let hit = document.elementFromPoint(...at);
    for (let s; hit && (s = rootOf(hit));) { const d = s.elementFromPoint(...at); if (!d || d === hit) break; hit = d; }
    for (; hit; hit = up(hit)) if (own.includes(hit)) return false;
  }
}
e.scrollIntoView({block: 'center', inline: 'nearest', behavior: 'instant'});
return new Promise(ok => setTimeout(() => ok(true), 80));  // what the page draws on a scroll
