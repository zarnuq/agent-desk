// What `scroll` can move: the containers a control sits in, then the page.
const up = (x) => x.assignedSlot || x.parentElement || x.getRootNode().host || null;
const page = document.scrollingElement || document.documentElement;
const scrollers = (e) => { const out = [];  // innermost first, the page last
  for (let x = e; x && x !== page && x !== document.body; x = up(x))
    if (x.scrollHeight > x.clientHeight + 1 && /auto|scroll|overlay/.test(getComputedStyle(x).overflowY)) out.push(x);
  return out.concat(page); };
