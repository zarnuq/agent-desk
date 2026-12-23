"""Checks that need no desktop: python3 tests/unit.py"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / 'helpers'))
from browser import (Usage, drag_steps, format_console, normalize_url, parse_fill, parse_storage,  # noqa: E402
                     describe, render_report, upload_files)

CASES = {
    'localhost': 'http://localhost',
    'localhost:3000/a?b=1': 'http://localhost:3000/a?b=1',
    'LOCALHOST:80': 'http://LOCALHOST:80',
    'app.localhost:5173': 'http://app.localhost:5173',
    '127.0.0.1:8080': 'http://127.0.0.1:8080',
    '[::1]:5173/x': 'http://[::1]:5173/x',
    '192.168.1.5:80': 'http://192.168.1.5:80',
    '10.0.0.2': 'http://10.0.0.2',
    '172.20.1.1:9000': 'http://172.20.1.1:9000',
    '172.32.1.1': 'https://172.32.1.1',
    'example.com/x': 'https://example.com/x',
    'example.com:8443': 'https://example.com:8443',
    'https://x.org': 'https://x.org',
    'http://localhost:3000': 'http://localhost:3000',
    'file:///tmp/a.html': 'file:///tmp/a.html',
    'about:blank': 'about:blank',
    'data:text/html,hi': 'data:text/html,hi',
    'moz-extension://abc/page.html': 'moz-extension://abc/page.html',
    '/tmp/a b.html': 'file:///tmp/a%20b.html',
    '/tmp/nonexistent-agent-desk.html#sec': 'file:///tmp/nonexistent-agent-desk.html#sec',
    'user:pass@localhost:3000': 'http://user:pass@localhost:3000',
    'user@example.com/x': 'https://user@example.com/x',
    'router': 'http://router',
    'nas:5000/ui': 'http://nas:5000/ui',
    'printer.local': 'http://printer.local',
    'pi.home.arpa:8080': 'http://pi.home.arpa:8080',
    '100.100.1.2': 'http://100.100.1.2',
    'javascript:void(0)': 'javascript:void(0)',
    'mailto:a@b.c': 'mailto:a@b.c',
}

failed = 0
for raw, want in CASES.items():
    got = normalize_url(raw)
    if got != want:
        failed += 1
        print(f'FAIL {raw!r}: {got!r} != {want!r}')
try:
    normalize_url('  ')
    failed += 1
    print('FAIL empty url accepted')
except Usage:
    pass
rel = normalize_url('./a.html')
if not (rel.startswith('file:///') and rel.endswith('/a.html')):
    failed += 1
    print(f'FAIL ./a.html: {rel!r}')
print(f'{len(CASES) + 2 - failed}/{len(CASES) + 2} url cases pass')

fills = 0
def fill_case(args, want):
    global failed, fills
    fills += 1
    try:
        got = parse_fill(list(args))
    except Usage:
        got = Usage
    if got != want:
        failed += 1
        print(f'FAIL fill {args!r}: {got!r} != {want!r}')

fill_case(['a=1', 'b=x=y'], [('a', '1'), ('b', 'x=y')])
fill_case(['Email=', ' Name =Ada'], [('Email', ''), ('Name', 'Ada')])
fill_case(['a'], Usage)
fill_case([], Usage)
fill_case(['=v'], Usage)
fill_case(['Name=a', 'name=b'], Usage)
fill_case(['a=1', '--json', '-'], Usage)
print(f'{fills} fill parse cases run')

steps = drag_steps('A', 'B')
kinds = [s['type'] for s in steps]
if kinds[:2] != ['pointerMove', 'pointerDown'] or kinds[-1] != 'pointerUp' or steps[-2]['origin'] != 'B' \
        or kinds.count('pointerDown') != 1:
    failed += 1
    print(f'FAIL drag_steps: {kinds}')
print('drag steps checked')

ALL = {'cookies', 'local', 'session', 'idb'}
for args, want in [([], (None, False)), (['list'], (None, False)), (['clear', '--confirmed'], (ALL, True)),
                   (['clear', '--local'], ({'local'}, False)), (['clear', '--cookies', '--idb', '--confirmed'],
                                                                ({'cookies', 'idb'}, True)),
                   (['clear', '--bogus'], Usage), (['wipe'], Usage)]:
    try:
        got = parse_storage(args)
    except Usage:
        got = Usage
    if got != want:
        failed += 1
        print(f'FAIL storage {args!r}: {got!r} != {want!r}')
print('storage parse checked')

import os, tempfile  # noqa: E401,E402
home, repo = Path.home(), Path(__file__).resolve().parent.parent
with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
    tmp = Path(tmp)
    (tmp / 'ok.txt').write_text('x')
    (tmp / '.hidden').mkdir()
    (tmp / '.hidden' / 'k').write_text('x')
    (tmp / 'link').symlink_to(repo / 'README.md')
    def outside(paths, cwd=tmp):
        return [str(f) for f in upload_files(paths, cwd, home)[1]]
    checks = {
        'tmp file allowed': outside([str(tmp / 'ok.txt')]) == [],
        'dot path needs confirm': outside([str(tmp / '.hidden' / 'k')]) != [],
        'symlink out of tmp needs confirm and is sent resolved':
            upload_files([str(tmp / 'link')], tmp, home)[0] == [repo / 'README.md'] and outside([str(tmp / 'link')]) != [],
        'cwd project file allowed': outside([str(repo / 'README.md')], cwd=repo) == [],
        'home as cwd opens nothing': outside([str(repo / 'README.md')], cwd=home) != [],
        'cwd outside home and tmp ignored': outside(['/etc/hostname'] if Path('/etc/hostname').exists() else [], cwd=Path('/etc'))
            == (['/etc/hostname'] if Path('/etc/hostname').exists() else []),
    }
    os.environ['TMPDIR'] = '/'
    checks['TMPDIR does not widen'] = outside([str(repo / 'README.md')], cwd=home) != []
    for name, bad in [('newline', str(tmp / 'ok.txt') + '\n/etc/passwd'), ('missing', str(tmp / 'nope'))]:
        try:
            upload_files([bad], tmp, home)
            checks[f'{name} refused'] = False
        except Usage:
            checks[f'{name} refused'] = True
for name, ok in checks.items():
    if not ok:
        failed += 1
        print(f'FAIL upload: {name}')
print(f'{len(checks)} upload policy cases run')

got = format_console([{'t': 3, 'kind': 'console', 'msg': 'again'}, {'t': 1, 'kind': 'error', 'msg': 'Error: boom', 'src': 'a.js:4'},
                      {'t': 4, 'kind': 'console', 'msg': 'again'}, {'t': 2, 'kind': 'console', 'msg': 'again'}])
want = 'error     Error: boom  (a.js:4)\nconsole   again  ×3'
if got != want or format_console([]) != 'no errors or warnings' or '… 1 earlier' not in format_console(
        [{'t': i, 'kind': 'warn', 'msg': str(i)} for i in range(3)], limit=2):
    failed += 1
    print(f'FAIL format_console: {got!r}')
print('console format checked')

clean = render_report('http://x/', 'T', '10x10', [], [], False).split('\n')
bad = render_report('http://x/', '', '10x10', [{'kind': 'error', 'msg': 'boom', 'src': 'a.js:1'}],
                    [(404, {'kind': 'link', 'url': 'http://x/n', 'text': 'N'})], True)
if clean[2] != 'PASS' or clean.count('(none)') != 2 or not bad.split('\n')[2].startswith('FAIL: 1 page errors, 1 dead') \
        or '- error: boom (a.js:1)' not in bad or '- 404 link http://x/n "N"' not in bad or 'recording started' not in bad:
    failed += 1
    print(f'FAIL render_report: {bad!r}')
print('report render checked')

for verb, args, url, want in [
        ('press', ['Name', '--text', 'hunter2'], 'https://x.org/login?next=1', "Filled 'Name' on x.org/login"),
        ('fill', ['Name=Ada', 'Card=4111'], 'file:///tmp/f.html', "Filled 'Name', 'Card' on f.html"),
        ('type', ['my secret'], None, 'Typed into the page'),
        ('open', ['localhost:3000/a?token=abc#x'], None, 'Opened localhost:3000/a'),
        ('press', ['Save'], None, "Pressed 'Save'"),
        ('viewport', ['reset'], None, 'Reset the viewport'),
        ('js', ['return document.cookie'], 'http://h/p', 'Ran a page script on h/p'),
        ('wait', ['--text', 'Welcome back Ada'], None, 'Waited for the page')]:
    got = describe(verb, args, url)
    if got != want:
        failed += 1
        print(f'FAIL describe {verb} {args}: {got!r} != {want!r}')
print('describe checked')
sys.exit(1 if failed else 0)
