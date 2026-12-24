// What the recorder keeps under KEY. An entry `console` or `net` has shown is marked as read, not dropped:
// `report` counts it too. `before`: from before this page was last loaded.
const [key, keep] = arguments, store = window.__agentDeskStore;
if (!store) return [];
const all = store.load(key), start = performance.timeOrigin;
const out = [];  // of this script's own kind: a page may have given its arrays a toJSON
for (const e of all) out.push({...e, read: !!e.read, before: e.t < start - 5});
if (!keep) { for (const e of all) e.read = true; store.save(key, all, all.length); }
return out;
