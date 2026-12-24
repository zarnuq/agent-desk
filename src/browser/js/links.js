// Every link-like reference in the page (shadow roots too), absolute, with a
// missing in-page #fragment found here rather than over the network.
const out = [], seen = new Set();
const add = (kind, url, text, e) => {
  if (!url) return;
  let u; try { u = new URL(url, document.baseURI); } catch (err) { out.push({kind, url, text, bad: 'malformed'}); return; }
  if (seen.has(kind + u.href)) return;
  seen.add(kind + u.href);
  let bad = null;
  const here = new URL(location.href); here.hash = ''; const there = new URL(u.href); there.hash = '';
  if (kind === 'link' && u.hash.length > 1 && there.href === here.href) {
    let id = u.hash.slice(1);
    try { id = decodeURIComponent(id); } catch (err) {}  // a stray % is no reason to stop
    // #/users and #!users are routes of the page's own script, #top is always there.
    if (!/^(top$|[\/!]|:~:)/i.test(id) && !document.getElementById(id) && !document.getElementsByName(id).length) bad = 'missing #' + id;
  }
  out.push({kind, url: u.href, text: (text || '').replace(/\s+/g, ' ').trim().slice(0, 60), bad});
};
for (const e of deepAll('a[href], area[href]')) add('link', e.getAttribute('href'), e.innerText || e.title || e.getAttribute('aria-label'), e);
for (const e of deepAll('img[src], source[src], video[src], audio[src]')) add('media', e.getAttribute('src'), e.alt, e);
for (const e of deepAll('img')) if (e.complete && e.naturalWidth === 0 && e.getAttribute('src')) {
  const hit = out.find(o => o.kind === 'media' && o.url === e.src); if (hit && !hit.bad) hit.bad = 'image did not load';
}
for (const e of deepAll('link[href]')) add((e.rel || 'link').split(' ')[0] === 'stylesheet' ? 'style' : 'head', e.getAttribute('href'), e.rel, e);
for (const e of deepAll('script[src]')) add('script', e.getAttribute('src'), '', e);
for (const e of deepAll('iframe[src]')) add('frame', e.getAttribute('src'), e.title, e);
return out;
