#!/usr/bin/python3
"""The browser verbs on pages from a small local server, in Firefox and in Chromium.

    python3 tests/pages.py [--part firefox|chromium]

Like sessions.py: this checkout's release build, a runtime base of its own.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import subprocess
import threading
import time

from harness import A, DESK, ENV, check, desk, main, until

PAGE = """<!doctype html><title>shop</title>
<script>console.error('while loading'); fetch('/missing.json'); undefinedFunction();</script>
<img src="/gone.png" alt=gone>
<label>Colour <input type=color id=colour value="#000000"></label>
<label>Day <input type=date id=day></label><label>At <input type=time id=at></label>
<label>Size <input type=range id=size min=0 max=10 step=2></label>
<label>Toppings <select id=top multiple><option>Ham<option>Olives<option>Corn</select></label>
<form><label>Email <input type=email name=e required></label><button>Order</button></form>
<table><tr><th>Item<th>Price<tr><td>Tea<td>3<tr><td>Cake<td>4</table>
<button id=twice ondblclick="say('twice')">Twice</button>
<button oncontextmenu="say('right'); return false">Menu</button>
<a href="/file" download>Get file</a><a href="/second">Second</a><a href="/dead">Dead</a>
<iframe src="/inner" width=300 height=80></iframe><p id=out>none</p>
<script>const say = t => { out.textContent = t; };</script>"""


class Site(BaseHTTPRequestHandler):
    def do_GET(self):
        pages = {'/': PAGE, '/second': '<title>second</title><p>Second page', '/inner': '<button onclick="this.textContent=\'pressed\'">Inside</button>'}
        body, kind, code = pages.get(self.path, 'gone'), 'text/html', 200 if self.path in pages else 404
        if self.path == '/file':
            body, kind, code = 'data', 'application/octet-stream', 200
        self.send_response(code)
        self.send_header('Content-Type', kind)
        if self.path == '/file':
            self.send_header('Content-Disposition', f'attachment; filename="agent desk test {A}.txt"')
        self.end_headers()
        self.wfile.write(body.encode())

    def log_message(self, *_):
        pass


def code(*args):
    p = subprocess.run([DESK, *map(str, args)], capture_output=True, text=True, env=ENV, timeout=60)
    return p.returncode, p.stdout + p.stderr


def part_for(binary):
    def part(tmp, reach):
        if not shutil.which(binary):
            return print(f'skip {binary} is not installed')
        server = ThreadingHTTPServer(('127.0.0.1', 0), Site)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        site = f'http://127.0.0.1:{server.server_port}'
        desk('-s', A, 'start', '--width', 1400, '--height', 1000)
        b = ('-s', A, 'browser')
        try:
            desk(*b, 'start', '--binary', binary, site + '/')
            check_page(b, site, tmp)
        finally:
            server.shutdown()
            for got in Path.home().joinpath('Downloads/agent-desk').glob(f'agent desk test {A}*'):
                got.unlink()
    return part


def check_page(b, site, tmp):
    js = lambda script: json.loads(desk(*b, 'js', script))
    out = lambda: js('return document.getElementById("out").textContent')
    title = lambda: js('return document.title')
    check('start with a URL opens it', title() == 'shop')
    said = desk(*b, 'console', '--keep')
    check('the console has what failed while loading', all(x in said for x in ('while loading', 'undefinedFunction', 'gone.png')))
    said = desk(*b, 'net', '--failed')
    check('so does net', '404' in said and 'missing.json' in said)
    desk(*b, 'reload')
    check('and again after a reload', 'undefinedFunction' in desk(*b, 'console'))

    c, said = code(*b, 'fill', 'Colour=#ff8800', 'Day=2026-12-24', 'At=09:30', 'Size=4', 'Toppings=Ham,Corn')
    check('special fields are filled', c == 0 and 'MISMATCH' not in said)
    held = js('return [colour.value, day.value, at.value, size.value, [...top.selectedOptions].map(o => o.text)].join(" ")'.replace('top.', 'document.getElementById("top").'))
    check('with what was asked', held == '#ff8800 2026-12-24 09:30 4 Ham,Corn')
    c, said = code(*b, 'fill', 'Day=2026-02-31', 'Email=x@y.z')
    check('an impossible date is refused, and nothing else is filled', c != 0 and js('return document.querySelector("[name=e]").value') == '')
    desk(*b, 'fill', 'Email=nonsense')
    desk(*b, 'press', 'Order', ok=None)
    check("the browser's own complaint is shown", '[invalid: ' in desk(*b, 'controls'))

    check('table prints rows', 'Tea\t3\nCake\t4' in desk(*b, 'table', 0))
    check('or JSON', ['Cake', '4'] in json.loads(desk(*b, 'table', 0, '--json')))
    desk(*b, 'pdf', tmp / 'page.pdf')
    check('pdf writes one', (tmp / 'page.pdf').read_bytes().startswith(b'%PDF'))
    check('perf names the slowest files', 'missing.json' in desk(*b, 'perf') or 'gone.png' in desk(*b, 'perf'))
    desk(*b, 'press', 'Twice', '--double')
    check('a double click', out() == 'twice')
    desk(*b, 'press', 'Menu', '--right')
    check('a right click', out() == 'right')

    names = set()
    for _ in range(2):
        said = desk(*b, 'download', 'Get file')
        names.update(p.name for p in Path.home().joinpath('Downloads/agent-desk').glob(f'agent desk test {A}*'))
    check('a second download of the same name is a new file', len(names) == 2)

    check('frames are numbered', '0' in desk(*b, 'frames'))
    check('a frame that is not there is refused', code(*b, 'frame', 7)[0] == 3)
    desk(*b, 'frame', 0)
    desk(*b, 'press', 'Inside')
    check('controls in a frame', 'pressed' in desk(*b, 'read'))
    desk(*b, 'frame', 'top')

    desk(*b, 'press', 'Second')
    until('a link is followed', lambda: 'Second page' in desk(*b, 'read'))
    desk(*b, 'back')
    check('back', title() == 'shop')
    desk(*b, 'forward')
    check('forward', title() == 'second')
    check('a missing page says 404', 'HTTP 404' in desk(*b, 'open', site + '/dead', ok=None))
    started = time.monotonic()
    c, said = code(*b, 'open', 'http://127.0.0.1:1/')
    check('a dead address fails, soon', c == 1 and time.monotonic() - started < 15)
    desk(*b, 'open', site + '/')
    c, said = code(*b, 'links', '--check')
    check('links finds the dead one', c == 1 and '/dead' in said and '/second' not in ''.join(x for x in said.splitlines() if '404' in x))
    c, said = code(*b, 'open', site, '--new-tba')
    check('a flag typed wrong is refused, with a hint', c == 2 and '--new-tab' in said)
    check('no value is in the history', 'nonsense' not in desk('-s', A, 'history', 200) and 'Filled' in desk('-s', A, 'history', 200))
    desk(*b, 'stop')


if __name__ == '__main__':
    main({name: part_for(name) for name in ('firefox', 'chromium')}, {})
