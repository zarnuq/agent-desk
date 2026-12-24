const [ref, dir, n] = arguments;
const s = scrollers(ref === null ? null : byRef(ref))[0], from = s.scrollTop;
const height = s.scrollHeight;
const step = (s === page ? innerHeight : s.clientHeight) * .8 * n;
s.scrollTo({top: {down: from + step, up: from - step, top: 0, bottom: s.scrollHeight, stay: from}[dir], behavior: 'instant'});
return new Promise(ok => setTimeout(() => ok({moved: Math.round(s.scrollTop - from), height,
  room: s.scrollHeight > s.clientHeight + 1,
  what: s === page ? 'the page' : s.tagName.toLowerCase() + (s.id ? '#' + s.id : [...s.classList].slice(0, 2).map(k => '.' + k).join(''))}), 300));
