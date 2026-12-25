#!/usr/bin/python3
"""The pane, on a desktop of its own: it is a window, and must never open on the person's screen.

    python3 tests/pane.py [--reach PATH] [--part NAME[,NAME...]] [--jobs N]

Each part starts a disposable desktop (HOST), opens the pane there, and drives it with that
desktop's mouse and keyboard. The sessions in its tabs have a runtime base of their own, and
take HOST for the host: a take-over joins their clipboard with HOST's, never with the person's.
"""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time
import zlib

from harness import BASE, DESK, ENV, KITTY, check, desk, main, status

HOST = Path(f'{BASE}-host')
A, B = 'alpha', 'bravo'
WIDTH, HEIGHT = 1400, 900
VIEW = (560, 500)  # inside the picture of the open tab
ROW = 104  # the toolbar's middle
RUNNER = (800, ROW)  # its field for a command
TABLE = {}  # part name: function


def until(what, test, timeout=10):
    end = time.monotonic() + timeout
    while not (value := test()):
        if time.monotonic() > end:
            raise AssertionError(what)
        time.sleep(.05)
    print('ok', what)
    return value


def host(*args, **more):
    return desk(*args, AGENT_DESK_RUNTIME=str(HOST), **more)


def pixel(x, y):
    """The colour at one point of HOST's screen."""
    path = HOST / 'pixel.png'
    host('shot', '--region', x, y, 2, 2, path)
    png, at, data = path.read_bytes(), 8, b''
    while at < len(png):
        size, kind = int.from_bytes(png[at:at + 4], 'big'), png[at + 4:at + 8]
        data += png[at + 8:at + 8 + size] if kind == b'IDAT' else b''
        at += size + 12
    return tuple(zlib.decompress(data)[1:4])  # the first pixel is the same under every filter


def near(a, b):
    return all(abs(x - y) < 12 for x, y in zip(a, b))


def read(x, y, w, h):
    """The text there, as read at three sizes: small text on a dark strip fools tesseract at some."""
    text = ''
    for scale in (1, 2, 3):
        host('shot', '--region', x, y, w, h, '--scale', scale, HOST / 'text.png')
        text += subprocess.run(['tesseract', HOST / 'text.png', '-', '--psm', '6'], capture_output=True, text=True, check=True).stdout
    return text


def find(text):
    x, y = host('find-text', text, '--timeout', 5).splitlines()[0].split()[:2]
    return int(x), int(y)


def tabs():
    return read(0, 0, 1080, 44)


def key(*chords):
    host('key', *chords)


def click(x, y, button='left'):
    host('click', button, x, y, '--force')


def children(pid):
    found = []
    for stat in Path('/proc').glob('[0-9]*/stat'):
        try:
            if int(stat.read_text().rsplit(')', 1)[1].split()[1]) == pid:
                found.append(int(stat.parent.name))
        except (OSError, IndexError):
            pass  # it has just ended
    return found


def supervisor(name):
    return json.loads((BASE / 'sessions' / name / 'supervisor.json').read_text())['pid']


def command_line(pid):
    return Path(f'/proc/{pid}/cmdline').read_bytes().decode(errors='replace').replace('\0', ' ')


# Prints each key and click it gets (the kitty protocol: CODE;MODS:EVENT, 3 is a release) to a
# file, and fills the terminal with colour N when it gets the digit N.
RECORDER = r'''
import os, re, sys, tty
tty.setraw(0)
os.write(1, b'\x1b[>11u\x1b[?1000h\x1b[?1006h\x1b[?25l')
with open(sys.argv[1], 'w', buffering=1) as f:
    f.write('ready\n')
    while True:
        for m in re.findall(rb'\x1b\[<?[0-9;:]*[A-Za-z~]|.', os.read(0, 65536), re.S):
            f.write(m.decode(errors='replace').replace('\x1b', 'ESC') + '\n')
            if d := re.match(rb'\x1b\[(49|5[0-7])u', m):
                os.write(1, b'\x1b[4%dm\x1b[2J' % (int(d[1]) - 48))
'''
RED, GREEN, BLUE = (0xcc, 4, 3), (0x19, 0xcb, 0), (0xd, 0x73, 0xcc)  # kitty's colours 1, 2 and 4


class Recorder:
    def __init__(self, session, tmp, title='recorder'):
        self.s, self.file = session, tmp / f'{session}-{title}.keys'
        script = tmp / 'recorder.py'
        script.write_text(RECORDER)
        terminal = [*KITTY, '-o', 'clear_all_shortcuts=yes', '--title', title, sys.executable, '-I', script, self.file]
        self.pid, self.window = desk('-s', session, 'run', '--wait-window', title, '--', *terminal).split()
        until(f'{title} is ready in {session}', lambda: self.file.exists() and self.got())

    def got(self):
        return self.file.read_text().split()

    def fill(self, color):
        """The agent paints the terminal."""
        desk('-s', self.s, 'key', color)


class Pane:
    def __init__(self, tmp, first=None, binary=DESK, **env):
        env = {'AGENT_DESK_RUNTIME': str(BASE), 'XDG_CONFIG_HOME': str(tmp / 'config'), 'XDG_DATA_HOME': str(tmp / 'data'),
               'AGENT_DESK_PANE_DEBUG': '1'} | env
        # What it would open on: HOST's display, or nothing is opened at all.
        seen = tmp / 'display'
        seen.unlink(missing_ok=True)
        host('run', '--', 'sh', '-c', f'echo "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" > {seen}.new; mv {seen}.new {seen}')
        until('HOST names its display', seen.exists)
        if Path(seen.read_text().strip()).parent != HOST / 'session':
            raise SystemExit(f'the pane would open on {seen.read_text()}')
        out = host('run', '--wait-window', 'Agent desk', '--', 'env', *(f'{k}={v}' for k, v in env.items()), binary, 'pane')
        self.pid, self.window = map(int, out.split())
        until('the pane says which tab is open', lambda: self.tab())
        if first:
            self.open(first)

    def tab(self):
        try:
            return json.loads((BASE / 'pane.json').read_text())['session']
        except FileNotFoundError:
            return None

    def open(self, name):
        names = ['main', *sorted(p.name for p in (BASE / 'sessions').iterdir())]
        key(f'Ctrl+Alt+{names.index(name) + 1}')
        until(f'the tab {name} opens', lambda: self.tab() == name)

    def control(self, name, on=True):
        """Take over or hand back with the button."""
        click(WIDTH - 52, ROW)
        until(f'{"take over" if on else "hand back"} reaches {name}', lambda: status(name)['manual'] == on and status(name)['paused'] == on)
        want = (0xcb, 0xa6, 0xf7)  # the frame around a screen that takes input
        until('and the pane shows it', lambda: any(near(pixel(VIEW[0], y), want) for y in range(127, 175, 2)) == on)

    def ticks(self):
        return sum(int(x) for x in Path(f'/proc/{self.pid}/stat').read_text().rsplit(')', 1)[1].split()[11:13])


def part(width=WIDTH, height=HEIGHT, sessions=(A,), size=(1000, 700)):
    """A test on a fresh HOST with these sessions running, everything stopped after it."""
    def wrap(test):
        def run(tmp, reach):
            more = ['--reach', reach] if reach else []
            for k in ('DISPLAY', 'DBUS_SESSION_BUS_ADDRESS'):
                ENV.pop(k, None)
            # Nothing of the person's: no display, settings, state or data.
            ENV.update(WAYLAND_DISPLAY='none', XDG_STATE_HOME=str(tmp / 'state'), XDG_CONFIG_HOME=str(tmp / 'config'), XDG_DATA_HOME=str(tmp / 'data'))
            ENV['XDG_CACHE_HOME'] = os.environ.get('XDG_CACHE_HOME') or str(Path.home() / '.cache')  # the private WayVNC
            (tmp / 'config').mkdir()
            started = []
            try:
                host('start', '--width', width, '--height', height, *more)
                display = json.loads((HOST / 'environment.json').read_text())['WAYLAND_DISPLAY']
                ENV['WAYLAND_DISPLAY'] = str(HOST / 'session' / display)
                if sessions:
                    desk('-s', ','.join(sessions), 'start', '--width', size[0], '--height', size[1], *more)
                test(tmp, started)
            except BaseException:
                log = os.environ.get('PANE_TEST_KEEP')
                if log and HOST.exists():
                    subprocess.run([DESK, 'shot', f'{log}/{test.__name__}.png'], env=ENV | {'AGENT_DESK_RUNTIME': str(HOST)}, capture_output=True)
                raise
            finally:
                for base in (HOST, BASE):
                    subprocess.run([DESK, '-s', 'all', 'stop'], env=ENV | {'AGENT_DESK_RUNTIME': str(base)}, capture_output=True)
                for pid in started:  # left behind by a supervisor that was killed
                    try:
                        os.killpg(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                shutil.rmtree(HOST, ignore_errors=True)
        TABLE[test.__name__] = run
        return test
    return wrap


@part(sessions=())
def tabs_follow(tmp, _):
    pane = Pane(tmp)
    check('a new pane opens main', pane.tab() == 'main')
    check('and says it is off', 'off' in read(300, 400, 600, 200))
    desk('-s', A, 'start', '--width', 800, '--height', 600)
    until('a session that starts gets a tab', lambda: A in tabs())
    pane.open(A)
    recorder = Recorder(A, tmp)
    recorder.fill(1)
    until('its picture is shown', lambda: near(pixel(*VIEW), RED))
    recorder.fill(2)
    until('and follows it', lambda: near(pixel(*VIEW), GREEN))

    x, y = find('+')
    long = 'bookkeeping-of-documents'
    host('look')
    click(x, y)
    host('wait-idle')
    key('Ctrl+a')
    host('type', '--', 'Bad name')
    key('Return')
    host('wait-idle')
    check('a bad name starts nothing', not (BASE / 'sessions' / 'Bad name').exists())
    key('Ctrl+a')
    host('type', '--', long)
    key('Return')
    until('+ starts a session and opens its tab', lambda: pane.tab() == long and status(long)['running'], 30)
    until('a long name is shown whole', lambda: 'documents' in tabs())
    host('wait-idle')
    click(WIDTH - 32, 22)
    until('the switch stops it', lambda: not status(long)['running'], 20)
    until('and the pane stays, saying so', lambda: 'off' in read(300, 400, 600, 200))
    pane.open(A)
    host('wait-idle')
    x, y = find('documents')
    click(x + 93, y)
    until('its × removes it', lambda: not (BASE / 'sessions' / long).exists())
    until('and its tab', lambda: 'documents' not in tabs())

    desk('-s', A, 'stop')
    desk('-s', A, 'remove')
    until('a removed session leaves main open', lambda: pane.tab() == 'main' and A not in tabs())


@part(sessions=(A, B))
def control(tmp, _):
    a, b = Recorder(A, tmp), Recorder(B, tmp)
    pane = Pane(tmp, A)
    click(*VIEW)
    host('type', '--', 'nobody')
    host('wait-idle')
    check('without control nothing arrives', a.got() == ['ready'])

    pane.control(A)
    check('and the agent is refused', 'paused' in desk('-s', A, 'key', 'x', ok=False))
    check('the other session is not touched', not status(B)['paused'])
    click(*VIEW)
    until('a click arrives where it was made', lambda: any(k.startswith('ESC[<0;') for k in a.got()))
    host('type', '--', 'aZ ~€')
    until('text arrives, Unicode too', lambda: {'ESC[97u', 'ESC[122;2u', 'ESC[32u', 'ESC[96;2u', f'ESC[{ord("€")}u'} <= set(a.got()))

    for chord, want in [('Ctrl+minus', '45;5u'), ('Ctrl+apostrophe', '39;5u'), ('Ctrl+plus', '61;6u'), ('Ctrl+Shift+z', '122;6u'), ('Alt+x', '120;3u'),
                        ('Shift+Tab', '9;2u'), ('Ctrl+Shift+1', '49;6u'), ('Ctrl+c', '99;5u'), ('Ctrl+v', '118;5u'), ('F5', '15~'), ('Escape', '27u'), ('Down', 'B'),
                        ('Ctrl+Alt+t', '116;7u'), ('Ctrl+backslash', '92;5u'), ('Alt+comma', '44;3u'), ('Shift+Return', '13;2u'), ('Page_Up', '5~')]:
        key(chord)
        until(f'{chord} arrives', lambda: f'ESC[{want}' in a.got())
    host('scroll', 'down', 2)
    until('the wheel arrives', lambda: sum(k.startswith('ESC[<65;') for k in a.got()) == 2)

    key('--down', 'Control_L')
    until('a held key is held there', lambda: a.got()[-1] == 'ESC[57442;5u')
    b_tab = find(B)
    click(*b_tab)
    until('another tab opens', lambda: pane.tab() == B)
    until('what was held is let go behind it', lambda: a.got()[-1].startswith('ESC[57442;1:3u'))
    key('--up', 'Control_L')
    before = a.got()
    click(*VIEW)
    host('type', '--', 'lost')
    host('wait-idle')
    check('input goes to neither while that tab is not driven', b.got() == ['ready'] and a.got() == before)
    desk('-s', B, 'view', '--no-open')
    (BASE / 'pane.show').write_text(A)
    until('a request opens a tab', lambda: pane.tab() == A)
    (BASE / 'pane.show').write_text(B)
    until('a request while driving is dropped', lambda: not (BASE / 'pane.show').exists())
    host('wait-idle')
    check('and leaves the tab', pane.tab() == A)

    click(*RUNNER)
    host('wait-idle')
    host('type', '--', 'zq')
    host('wait-idle')
    check('typing in the runner stays in the pane', 'ESC[113' not in ''.join(a.got()[len(before):]))
    key('Escape')

    key('--hold', 1500, 'Ctrl+Alt+space')
    until('the chord hands back', lambda: not status(A)['manual'])
    host('wait-idle')
    said = [json.loads(line)['text'] for line in (BASE / 'sessions' / A / 'activity.jsonl').read_text().splitlines()]
    check('once, however long it is held', said.count('handed back') == 1 and said.count('took over') == 1 and not status(A)['paused'])
    before = a.got()
    click(*VIEW)
    host('type', '--', 'after')
    host('wait-idle')
    check('after handing back nothing arrives', a.got() == before)
    check('the history says what you did', {'clicked', 'typed'} <= set(said) and not any('nobody' in s or 'aZ' in s for s in said))


@part()
def private_text(tmp, _):
    """What is typed is never an argument: any user can read those with ps."""
    log, wtype = tmp / 'wtype.log', tmp / 'bin/wtype'
    wtype.parent.mkdir()
    wtype.write_text(f'#!/bin/sh\necho "wtype $*" >> {log}\nexec {shutil.which("wtype")} "$@"\n')
    wtype.chmod(0o755)
    a = Recorder(A, tmp)
    pane = Pane(tmp, A, PATH=f'{wtype.parent}:{os.environ["PATH"]}')
    pane.control(A)
    click(*VIEW)
    host('type', '--', 'zażółćgęśląjaźń' * 12)
    until('all of it arrives', lambda: sum(k == f'ESC[{ord("ź")}u' for k in a.got()) == 12)
    check('through wtype', log.read_text().startswith('wtype'))
    check('which is not told it in its arguments', log.read_text().isascii())


@part()
def clipboard(tmp, _):
    a = Recorder(A, tmp)
    pane = Pane(tmp, A)
    host('clip', 'set', '--', f'echo pasted > {tmp}/pasted')
    click(*RUNNER)
    host('wait-idle')
    key('Ctrl+v', 'Return')
    until('the runner takes a paste', lambda: (tmp / 'pasted').exists())
    click(*RUNNER)
    host('wait-idle')
    host('type', '--', 'copied out')
    key('Ctrl+a', 'Ctrl+c')
    until('and gives a copy', lambda: host('clip', 'get') == 'copied out')
    key('Escape')
    pane.control(A)
    host('clip', 'set', '--', 'from outside €')
    until('take over brings the clipboard in', lambda: 'from outside €' == desk('-s', A, 'clip', 'get', ok=None))
    desk('-s', A, 'clip', 'set', '--', 'from inside €')
    until('and out', lambda: host('clip', 'get') == 'from inside €')
    pane.control(A, False)
    host('clip', 'set', '--', 'yours')
    host('wait-idle')
    check('and only then', desk('-s', A, 'clip', 'get') == 'from inside €')
    check('nothing of it was typed', a.got() == ['ready'])


@part(sessions=(A, B))
def runner(tmp, _):
    apps = tmp / 'data/applications'
    apps.mkdir(parents=True, exist_ok=True)
    for name in ('Zebra one', 'Zebra two', 'Other'):
        (apps / f'{name}.desktop').write_text(f'[Desktop Entry]\nType=Application\nName={name}\nExec=sh -c "echo {name} >> {tmp}/ran" %U\n')
    # An agent may have opened the pane: what the person does there is not in its name.
    pane = Pane(tmp, A, AGENT_DESK_AS='some-agent', XDG_DATA_DIRS=str(tmp / 'none'))
    click(*find('Apps'))
    until('the Apps menu lists what is installed', lambda: 'Zebra' in read(980, 110, 280, 140))
    host('type', '--', 'zebra')
    key('Down', 'Return')
    until('arrows and Enter start one', lambda: (tmp / 'ran').exists())
    check('the one that was chosen', (tmp / 'ran').read_text() == 'Zebra two\n')

    click(*RUNNER)
    host('wait-idle')
    host('type', '--', 'no-such-program')
    key('Return')
    until('a command that fails says so', lambda: 'not found' in read(0, 128, 1300, 32))
    click(*find('Dismiss'))
    until('until it is dismissed', lambda: 'not found' not in read(0, 128, 1300, 32))
    check('nothing was claimed for the agent', not status(A)['claim'])
    until('the history shows it', lambda: 'no-such-program' in read(1120, 130, 280, 200))

    click(*find('Stop'))
    until('Stop agent holds it', lambda: status(A)['paused'] and not status(A)['manual'])
    until('and offers to resume', lambda: 'Resume' in read(1080, 90, 320, 30))
    click(*find('Resume'))
    until('Resume agent lets it go on', lambda: not status(A)['paused'])

    # An app's window, from the row above.
    recorder = Recorder(A, tmp, 'chipped')
    until('a window gets a chip', lambda: 'chipped' in read(0, 46, 900, 30))
    x, y = find('chipped')
    click(x + 38, y)
    until('its × closes the window', lambda: not any(str(w['id']) == recorder.window for w in status(A)['windows']))


@part()
def dies(tmp, orphans):
    """A session whose supervisor, view server or compositor dies while it is shown."""
    old = Recorder(A, tmp, 'old')
    old.fill(1)
    pane = Pane(tmp, A)
    until('the desktop is shown', lambda: near(pixel(*VIEW), RED))
    pid = supervisor(A)
    orphans += children(pid)
    os.kill(pid, signal.SIGKILL)
    until('a killed one is no longer shown', lambda: 'off' in read(300, 400, 600, 200))

    desk('-s', A, 'start', '--width', 700, '--height', 900)
    new = Recorder(A, tmp, 'new')
    new.fill(4)
    until('the new desktop is shown, at its own size', lambda: near(pixel(*VIEW), BLUE) and not near(pixel(100, 500), BLUE))
    before = old.got()
    pane.control(A)
    click(*VIEW)
    key('x')
    until('and driven', lambda: 'ESC[120u' in new.got())
    check('not the old one', old.got() == before)
    pane.control(A, False)

    view = next(p for p in children(supervisor(A)) if 'view.vnc' in command_line(p))
    os.kill(view, signal.SIGKILL)
    until('a dead view server is replaced', lambda: any('view.vnc' in command_line(p) for p in children(supervisor(A)) if p != view))
    new.fill(2)
    until('and the pane shows the desktop again', lambda: near(pixel(*VIEW), GREEN))
    os.kill(status(A)['reach_pid'], signal.SIGKILL)
    until('a dead window manager is told from off, by name', lambda: 'Reach' in read(200, 400, 800, 200))
    host('wait-idle')
    click(WIDTH - 32, 22)
    until('the switch stops what is left', lambda: not (BASE / 'sessions' / A / 'control.sock').exists(), 20)
    until('and shows off', lambda: 'off' in read(300, 400, 600, 200))
    host('wait-idle')  # the switch rests while the stop is still ending
    click(WIDTH - 32, 22)
    until('and starts it again', lambda: status(A)['running'], 30)
    Recorder(A, tmp, 'third').fill(2)
    until('and the pane shows it', lambda: near(pixel(*VIEW), GREEN))

    bus = next(p for p in children(supervisor(A)) if command_line(p).startswith('dbus-run-session'))
    river = next(p for p in children(bus) if command_line(p).split()[0].endswith('river'))
    os.kill(river, signal.SIGKILL)
    until('a compositor that dies is named', lambda: 'river' in read(200, 400, 800, 200))


@part()
def one_pane(tmp, _):
    pane = Pane(tmp)
    lock = lambda: status(A)['viewer']
    until('the lock shows an open pane', lock)
    again = lambda runtime: subprocess.run([DESK, 'pane'], env=ENV | {'AGENT_DESK_RUNTIME': str(runtime)}, capture_output=True, text=True, timeout=20)
    second = again(BASE)
    check('a second one gives way', second.returncode == 0 and 'already open' in second.stderr)
    check('without changing the tab', pane.tab() == 'main' and not (BASE / 'pane.show').exists())
    check('one named after a session', 'already open' in again(BASE / 'sessions' / A).stderr)
    until('opens its tab', lambda: pane.tab() == A)
    check('pane.json holds the tab and nothing else', json.loads((BASE / 'pane.json').read_text()) == {'session': A})
    check('and the request is gone', not (BASE / 'pane.show').exists())
    pane.open('main')
    desk('-s', A, 'view')
    until('`view` opens the tab in the open pane', lambda: pane.tab() == A)
    pane.control(A)
    host('close', pane.window)
    host('wait', 'exit', pane.pid)
    until('closing it frees the lock', lambda: not lock())
    check('leaves the agent held, and the last tab named', status(A)['manual'] and pane.tab() == A)
    Pane(tmp)
    until('and a new one opens', lock)


@part()
def updated(tmp, _):
    """The binary is replaced under an open pane, as an update does."""
    binary = tmp / 'agent-desk'
    shutil.copy(DESK, binary)
    pane = Pane(tmp, A, binary)
    shutil.copy(DESK, tmp / 'new')
    os.rename(tmp / 'new', binary)
    pane.control(A)
    pane.control(A, on=False)


@part()
def updated_elsewhere(tmp, _):
    """The new version gets a folder of its own and the old one is deleted, as grabbit does it."""
    old, new = tmp / 'v1', tmp / 'v2'
    for folder in (old, new):
        folder.mkdir()
        shutil.copy(DESK, folder / 'agent-desk')
    path = f'{tmp}/bin:/usr/bin:/bin'
    (tmp / 'bin').mkdir()
    pane = Pane(tmp, A, old / 'agent-desk', PATH=path)
    subprocess.run([old / 'agent-desk', '-s', B, 'start'], env=ENV | {'PATH': path}, check=True, capture_output=True, timeout=60)
    shutil.rmtree(old)
    pane.control(A)  # nothing is installed: the pane still has its own build
    (tmp / 'bin/agent-desk').symlink_to(new / 'agent-desk')
    pane.control(A, on=False)
    host('close', pane.window)
    host('wait', 'exit', pane.pid)
    desk('-s', B, 'view')
    until('a desktop from before the update still opens the pane', lambda: status(B)['viewer'])
    until('which is the new build', lambda: any(os.readlink(f'/proc/{p}/exe') == str(new / 'agent-desk') for p in map(int, filter(str.isdigit, os.listdir('/proc')))
                                                if os.access(f'/proc/{p}/exe', os.R_OK) and 'pane' in command_line(p)))


@part(sessions=(A, B))
def side_by_side(tmp, _):
    a, b = Recorder(A, tmp), Recorder(B, tmp)
    pane = Pane(tmp, A)
    # Right of the tabs, from the right: the switch, its label, Compare, Grid, Single.
    click(*find('Compare'))
    until('two equal desktops compare as identical', lambda: 'identical' in read(0, 128, 900, 40))
    b.fill(1)
    until('a difference is counted', lambda: 'differ' in read(0, 128, 900, 40).replace('differences', ''))
    click(*find('Drive'))
    host('wait-idle')
    key('Ctrl+Alt+space')
    until('Drive both takes over both', lambda: status(A)['manual'] and status(B)['manual'])
    host('wait-idle')
    click(300, 500)
    key('4')
    until('and one key reaches both', lambda: 'ESC[52u' in a.got() and 'ESC[52u' in b.got())
    until('which makes them equal again', lambda: 'identical' in read(0, 128, 900, 40))
    key('Ctrl+Alt+space')
    until('and hands both back', lambda: not status(A)['manual'] and not status(B)['manual'])

    b.fill(2)
    click(*find('Grid'))
    until('the grid shows both at once', lambda: near(pixel(350, 500), BLUE) and near(pixel(1050, 500), GREEN))
    click(1050, 500)
    until('a tile opens its tab', lambda: pane.tab() == B and near(pixel(*VIEW), GREEN))


@part()
def many(tmp, _):
    for i in range(1, 17):
        (BASE / f'sessions/stopped-{i:02}').mkdir()
    pane = Pane(tmp, A)
    until('the first of many tabs are shown', lambda: 'stopped-02' in tabs() and 'stopped-16' not in tabs())
    plus = find('+')
    check('+ stays in sight', plus[0] > 900)
    key('Ctrl+Alt+Page_Up', 'Ctrl+Alt+Page_Up')
    until('the previous tab wraps around to the last', lambda: pane.tab() == 'stopped-16')
    until('and is scrolled to', lambda: 'stopped-16' in tabs())
    key('Ctrl+Alt+Page_Down')
    until('the next one to the first', lambda: pane.tab() == 'main')


@part(width=3000, height=1900)
def sizes(tmp, _):
    a = Recorder(A, tmp)
    a.fill(1)
    pane = Pane(tmp, A)
    until('a huge pane shows the desktop', lambda: near(pixel(1300, 1000), RED))
    key('Ctrl+Alt+space')
    until('takes over', lambda: status(A)['manual'])
    host('wait-idle')
    click(1300, 1000)
    # The picture is centred in 0..2670 by 126..1900, 8 px in; a cell is 9 x 18 or so.
    until('a click lands in the middle there', lambda: any(k.startswith('ESC[<0;') for k in a.got()))
    column, line = map(int, next(k for k in a.got() if k.startswith('ESC[<0;'))[7:-1].split(';'))
    check(f'at the right cell ({column}, {line})', 45 < column < 62 and 14 < line < 24)
    key('Ctrl+Alt+space')
    until('hands back', lambda: not status(A)['manual'])
    for w, h in ((640, 420), (420, 700), (300, 200)):
        host('geometry', pane.window, 0, 0, w, h)
        until(f'the pane is {w} x {h}', lambda: any(x['id'] == pane.window and (x['width'], x['height']) == (w, h) for x in json.loads(host('windows', '--json'))['windows']))
        host('wait-idle')
        for on in (True, False):
            click(w - 52, ROW)
            until(f'{"Take over" if on else "Hand back"} is in reach', lambda: status(A)['manual'] == on)
        host('wait-idle')
    host('geometry', pane.window, 0, 0, 2400, 1500)
    until('and it grows back', lambda: near(pixel(1000, 800), RED))


@part()
def quiet(tmp, _):
    a = Recorder(A, tmp)
    pane = Pane(tmp, A)

    def share(what, most):
        host('wait-idle')
        began, at = pane.ticks(), time.monotonic()
        time.sleep(3)
        used = (pane.ticks() - began) / os.sysconf('SC_CLK_TCK') / (time.monotonic() - at) * 100
        check(f'{what} takes {used:.1f} % of a CPU', used < most)
    share('an idle pane', 3)
    host('desktop', 2)
    share('one nobody sees', 2)
    host('desktop', 1)
    pane.control(A)
    click(*VIEW)
    key('--down', 'Down')
    until('a key is held', lambda: 'ESC[B' in a.got())
    host('desktop', 2)
    until('hiding the pane lets it go', lambda: a.got()[-1] == 'ESC[1;1:3B')
    key('--up', 'Down')
    key('z')  # with no other window there, HOST still sends it to the pane
    host('desktop', 1)
    host('wait-idle')
    key('x')
    until('once it is shown again it is driven', lambda: 'ESC[120u' in a.got())
    check('without what was typed meanwhile', 'ESC[122u' not in a.got())

    css = tmp / 'config/agent-desk/style.css'
    css.parent.mkdir(exist_ok=True)
    css.write_text('--mauve: #00ff00;')
    until('style.css is followed as it changes', lambda: near(pixel(WIDTH - 86, 96), (0, 255, 0)))
    css.unlink()
    until('and when it goes', lambda: near(pixel(WIDTH - 86, 96), (0xcb, 0xa6, 0xf7)))


if __name__ == '__main__':
    main(TABLE)
