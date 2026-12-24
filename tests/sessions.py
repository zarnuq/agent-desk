#!/usr/bin/python3
"""Several sessions at once, on a runtime base of its own: never the running desktop.

    python3 tests/sessions.py [--reach PATH] [--browser]

AGENT_DESK_BIN is the binary under test, else this checkout's release build.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
DESK = os.environ.get('AGENT_DESK_BIN') or str(ROOT / 'target/release/agent-desk')
BASE = Path(os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')) / f'agent-desk-t{os.getpid()}'
A, B = f't{os.getpid()}-a', f't{os.getpid()}-b'
ENV = {k: v for k, v in os.environ.items() if not k.startswith('AGENT_DESK')} | {'AGENT_DESK_RUNTIME': str(BASE)}


def desk(*args, ok=True, cwd=None, **env):
    p = subprocess.run([DESK, *map(str, args)], capture_output=True, text=True, env=ENV | env, cwd=cwd, timeout=100)
    if ok is not None and (p.returncode == 0) != ok:
        raise AssertionError(f'{args}: exit {p.returncode}\n{p.stdout}{p.stderr}')
    return p.stdout + p.stderr if ok is None or not ok else p.stdout


def status(name):
    return json.loads(desk('-s', name, 'status', '--json'))


def check(what, value):
    if not value:
        raise AssertionError(what)
    print('ok', what)


def until(what, test):
    end = time.monotonic() + 5
    while not test():
        if time.monotonic() > end:
            raise AssertionError(what)
        time.sleep(.1)
    print('ok', what)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--reach')
    ap.add_argument('--browser', action='store_true', help='also run a Firefox in each session')
    opt = ap.parse_args()
    tmp = Path(tempfile.mkdtemp(prefix='agent-desk-sessions-'))
    both = f'{A},{B}'
    try:
        # Started in a directory that is then deleted: apps must still start in a real one.
        gone = tmp / 'gone'
        gone.mkdir()
        desk('-s', both, 'start', '--width', 1000, '--height', 700, *(['--reach', os.path.relpath(opt.reach, gone)] if opt.reach else []), cwd=gone)
        gone.rmdir()
        pid = json.loads((BASE / 'sessions' / A / 'supervisor.json').read_text())['pid']
        check('the supervisor does not hold the directory start ran in', os.readlink(f'/proc/{pid}/cwd') == str(Path.home()))
        check('sessions lists both, main stopped', [(s['name'], s['running']) for s in json.loads(desk('sessions', '--json'))]
              == [('main', False), (A, True), (B, True)])

        out = {n: tmp / f'{n}.txt' for n in (A, B)}
        kitty = ['kitty', '--config', 'NONE', '-o', 'cursor_blink_interval=0', '-o', 'enable_audio_bell=no', '-o', 'confirm_os_window_close=0']
        desk('-s', both, 'run', '--wait-window', 'kitty', '--', *kitty, 'sh', '-c', f'pwd > {tmp}/{{}}.pwd; cat > {tmp}/{{}}.txt', cwd=tmp)
        until('run starts apps in the caller\'s directory', lambda: all(
            (tmp / f'{n}.pwd').exists() and (tmp / f'{n}.pwd').read_text().strip() == str(tmp) for n in (A, B)))
        desk('-s', both, 'wait-idle')
        check('diff: identical sessions are the same', 'same:' in desk('diff', A, B))

        desk('-s', A, 'type', '--', 'only here')
        desk('-s', A, 'key', 'Return')
        until('input reaches its own session only', lambda: out[A].read_text() == 'only here\n' and out[B].read_text() == '')
        desk('-s', A, 'wait-idle')
        said = desk('diff', A, B, '--diff', tmp / 'd.png', ok=False)
        check('diff: finds the typed text and where', 'different' in said and 'inside' in said and (tmp / 'd.png').exists())
        check('diff --mask hides it', 'same:' in desk('diff', A, B, '--mask', 0, 0, 1000, 700))
        desk('-s', B, 'type', '--', 'only here')
        desk('-s', B, 'key', 'Return')
        check('diff --timeout waits for the slower side', 'same:' in desk('diff', A, B, '--timeout', 5))

        desk('-s', A, 'clip', 'set', '--', 'from a')
        check('clipboards are separate', 'from a' not in desk('-s', B, 'clip', 'get', ok=None))

        line = desk('-s', both, 'claim', 'tester', 60).strip()
        check('one claim line for both', line.startswith('export AGENT_DESK_CLAIM=') and line.count(',') == 1)
        token = line.split('=', 1)[1]
        check('a claimed session refuses others', 'claimed by tester' in desk('-s', B, 'key', 'a', ok=False))
        desk('-s', both, 'key', 'a', AGENT_DESK_CLAIM=token)
        check('a wrong token is refused', 'claimed by tester' in desk('-s', B, 'key', 'a', ok=False, AGENT_DESK_CLAIM='x,y'))
        desk('-s', both, 'unclaim', AGENT_DESK_CLAIM=token)
        first = desk('-s', A, 'claim', 'one').strip().split('=', 1)[1]
        second = desk('-s', B, 'claim', 'one', AGENT_DESK_CLAIM=first).strip().split('=', 1)[1]
        desk('-s', both, 'unclaim', AGENT_DESK_CLAIM=second)
        print('ok claiming a second session keeps the first token')
        desk('-s', A, 'pause')
        check('pausing one leaves the other', status(A)['paused'] and not status(B)['paused'])
        desk('-s', A, 'resume')

        check('diff refuses a session with itself', 'two different' in desk('diff', A, A, ok=False))
        check('shot refuses one path for two', '{}' in desk('-s', both, 'shot', '/tmp/x.png', ok=False))
        desk('-s', both, 'shot', '{}.png', cwd=tmp)
        check('shot writes relative to the caller', all((tmp / f'{n}.png').exists() for n in (A, B)))

        config = {n: sorted(p.name for p in (BASE / 'sessions' / n / 'config/reach').iterdir()) for n in (A, B)}
        check('the host Reach config is not copied', config == {n: ['config.zon', 'zz-agent-desk.zon'] for n in (A, B)}
              and (BASE / 'sessions' / A / 'config/reach/config.zon').read_text() == (ROOT / 'src/session.zon').read_text())
        desk('-s', B, 'run', '--wait-window', 'rawkeys', '--', *kitty, '--title', 'rawkeys', 'sh', '-c', f'stty raw -echo; exec cat > {tmp}/raw')
        time.sleep(.3)
        desk('-s', B, 'key', 'Alt+Left', 'Alt+Up')
        until('Alt+arrows reach the app', lambda: (tmp / 'raw').read_bytes() == b'\x1b[1;3D\x1b[1;3A')
        desk('-s', B, 'key', 'Super+Shift+p')
        desk('-s', B, 'key', 'Super+Shift+q')
        until('Super+Shift+q closes the window, Super+Shift+p does not quit', lambda: len(status(B)['windows']) == 1 and status(B)['running'])
        desk('-s', B, 'key', 'Super+Tab')
        until('Super+Tab opens a terminal here', lambda: len(status(B)['windows']) == 2)
        desk('-s', B, 'key', 'Super+Shift+2')
        until('Super+Shift+2 sends it to desktop 2', lambda: sorted(w['desktop'] for w in status(B)['windows']) == [1, 2])

        win = status(A)['windows'][0]['id']
        if status(A)['desktop'] and opt.reach:
            desk('-s', A, 'send', win, 3)
            until('send moves a window off screen', lambda: [(w['desktop'], w['visible']) for w in status(A)['windows']] == [(3, False)])
            check('the view stays', status(A)['desktop'] == 1)
            desk('-s', A, 'shot', tmp / 'empty.png')
            desk('-s', A, 'shot', '--desktop', 3, tmp / 'three.png')
            check('shot --desktop shows it and comes back', status(A)['desktop'] == 1
                  and (tmp / 'three.png').read_bytes() != (tmp / 'empty.png').read_bytes())
            desk('compare', tmp / 'three.png', tmp / f'{A}.png')
            print('ok the hidden desktop looks as it did on screen')
            check('send refuses desktop 0', desk('-s', A, 'send', win, 0, ok=False))

        if opt.browser:
            page = tmp / 'page.html'
            page.write_text('<title>two</title><h1>Two browsers</h1><button>Go</button>')
            desk('-s', both, 'browser', 'start')
            desk('-s', both, 'browser', 'open', page)
            info = [json.loads((BASE / 'sessions' / n / 'browser.json').read_text()) for n in (A, B)]
            check('a browser each: own port, own profile', len({i['port'] for i in info}) == 2 and len({i['profile'] for i in info}) == 2)
            check('both read the page', desk('-s', both, 'browser', 'read').count('Two browsers') == 2)
            desk('-s', both, 'browser', 'stop')
            said = desk('-s', both, 'browser', 'start', '--port', 28999, ok=False)
            check('one explicit port goes to one session', 'already taken' in said and said.count('started') == 1)
            desk('-s', both, 'browser', 'stop', ok=None)

        check('remove refuses a running session', 'running' in desk('-s', A, 'remove', ok=False))
        desk('-s', A, 'stop')
        check('stopping one leaves the other', status(B)['running'] and 'stopped' in desk('-s', A, 'status'))
        desk('-s', 'all', 'shot', '{}.png', cwd=tmp)
        check('-s all with one session still expands {}', not (tmp / '{}.png').exists())
        desk('-s', A, 'remove')
        check('remove forgets it', not (BASE / 'sessions' / A).exists())
        check('main cannot be removed', "can't be removed" in desk('remove', ok=False))
        print('PASS')
    finally:
        for n in (A, B):
            subprocess.run([DESK, '-s', n, 'stop'], env=ENV, capture_output=True)
            shutil.rmtree(Path.home() / '.local/state/agent-desk/sessions' / n, ignore_errors=True)
        shutil.rmtree(BASE, ignore_errors=True)
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == '__main__':
    main()
