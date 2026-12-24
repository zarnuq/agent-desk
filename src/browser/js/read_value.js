const e = byRef(arguments[0]);
if (!e) return null;
if (e.tagName === 'SELECT') return [...e.selectedOptions].map(o => o.text.trim()).join(', ');
if (e.isContentEditable) return e.innerText.replace(/\s+/g, ' ').trim();
return e.value;
