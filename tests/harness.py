"""What the desktop tests share: a private runtime base, checks, and running parts side by side.

A test file is a dict of parts, each a function (tmp, reach) that starts the sessions it
needs. AGENT_DESK_BIN is the binary under test, else this checkout's release build.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
import queue
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
DESK = os.environ.get('AGENT_DESK_BIN') or str(ROOT / 'target/release/agent-desk')
BASE = Path(os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')) / f'agent-desk-t{os.getpid()}'
A, B = f't{os.getpid()}-a', f't{os.getpid()}-b'
STATE = Path(tempfile.gettempdir()) / f'{BASE.name}-state'  # not the user's: `start` writes there, and profiles land in it
ENV = {k: v for k, v in os.environ.items() if not k.startswith('AGENT_DESK')} | {'AGENT_DESK_RUNTIME': str(BASE), 'XDG_STATE_HOME': str(STATE)}


def desk(*args, ok=True, cwd=None, **env):
    p = subprocess.run([DESK, *map(str, args)], capture_output=True, text=True, env=ENV | env, cwd=cwd, timeout=100)
    if ok is not None and (p.returncode == 0) != ok:
        raise AssertionError(f'{args}: exit {p.returncode}\n{p.stdout}{p.stderr}')
    return p.stdout + p.stderr if ok is None or not ok else p.stdout


def raw(name, command, *args, **more):
    """One request as any same-user process could send it, without the CLI's own checks."""
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(str(BASE / 'sessions' / name / 'control.sock'))
        s.sendall(json.dumps({'command': command, 'args': [*map(str, args)], **more}).encode() + b'\n')
        return json.loads(s.makefile().readline())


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


class Watch:
    """`watch --json` as it arrives."""
    def __init__(self, name):
        self.p = subprocess.Popen([DESK, '-s', name, 'watch', '--json'], stdout=subprocess.PIPE, text=True, env=ENV)
        self.lines = queue.Queue()
        threading.Thread(target=lambda: [self.lines.put((time.monotonic(), json.loads(x))) for x in self.p.stdout], daemon=True).start()
        self.first = self.lines.get(timeout=5)[1]

    def until(self, what, test):
        """When the first state that passes arrived."""
        end = time.monotonic() + 5
        while True:
            try:
                at, state = self.lines.get(timeout=max(end - time.monotonic(), .01))
            except queue.Empty:
                raise AssertionError(what) from None
            if test(state):
                print('ok', what)
                return at


KITTY = ['kitty', '--config', 'NONE', '-o', 'cursor_blink_interval=0', '-o', 'enable_audio_bell=no', '-o', 'confirm_os_window_close=0']


def start(names, reach, tmp):
    """Sessions with a kitty that writes what is typed into it to NAME.txt."""
    # Started in a directory that is then deleted: apps must still start in a real one.
    gone = tmp / 'gone'
    gone.mkdir()
    desk('-s', names, 'start', '--width', 1000, '--height', 700, *(['--reach', os.path.relpath(reach, gone)] if reach else []), cwd=gone)
    gone.rmdir()
    # Two names: {} becomes each; one: it is that name.
    fill = (lambda s: s) if ',' in names else (lambda s: s.replace('{}', names))
    desk('-s', names, 'run', '--wait-window', 'kitty', '--', *KITTY, 'sh', '-c', fill(f'pwd > {tmp}/{{}}.pwd; cat > {tmp}/{{}}.txt'), cwd=tmp)
    desk('-s', names, 'wait-idle')


def on_one(check_part, *args):
    def part(tmp, reach):
        start(A, reach, tmp)
        check_part(A, *args, tmp)
    return part


def run_part(part, reach):
    tmp = Path(tempfile.mkdtemp(prefix='agent-desk-sessions-'))
    try:
        part(tmp, reach)
        print('PASS')
    finally:
        for n in (A, B):
            subprocess.run([DESK, '-s', n, 'stop'], env=ENV, capture_output=True)
        shutil.rmtree(STATE, ignore_errors=True)
        shutil.rmtree(BASE, ignore_errors=True)
        shutil.rmtree(tmp, ignore_errors=True)


def main(parts, browser_parts=None):
    browser_parts = browser_parts or {}
    ap = argparse.ArgumentParser()
    ap.add_argument('--reach', type=os.path.abspath)
    ap.add_argument('--browser', action='store_true', help='also the parts that need a browser')
    ap.add_argument('--part', type=lambda s: s.split(','), help=', '.join(parts | browser_parts))
    ap.add_argument('--jobs', type=int, default=4, help='parts at once')
    opt = ap.parse_args()
    every = parts | browser_parts
    names = opt.part or [*parts, *(browser_parts if opt.browser else ())]
    if len(names) == 1:
        return run_part(every[names[0]], opt.reach)

    def one(part):
        args = [sys.executable, sys.argv[0], '--part', part, *(['--reach', opt.reach] if opt.reach else [])]
        began = time.monotonic()
        p = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        print(f'== {part}: {"ok" if p.returncode == 0 else "FAILED"} in {time.monotonic() - began:.0f} s\n{p.stdout}', flush=True)
        return part, p.returncode

    # The longest first, so none is left to run alone at the end.
    names.sort(key=lambda p: p not in ('firefox', 'chromium', 'native', 'run'))
    with ThreadPoolExecutor(opt.jobs) as pool:
        failed = [part for part, code in pool.map(one, names) if code]
    print('FAILED: ' + ', '.join(failed) if failed else 'PASS all parts')
    sys.exit(bool(failed))
