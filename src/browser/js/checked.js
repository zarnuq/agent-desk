const e = byRef(arguments[0]); return !!(e && (e.checked || e.getAttribute('aria-checked') === 'true'));
