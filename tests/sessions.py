#!/usr/bin/python3
"""Several sessions at once, on a runtime base of its own: never the running desktop.

    python3 tests/sessions.py [--reach PATH] [--browser]

AGENT_DESK_BIN is the binary under test, else this checkout's release build.
"""
import argparse
import json
import os
import queue
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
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


def check_watch(name, kitty):
    w = Watch(name)
    check('watch starts with a whole state', w.first['running'] and w.first['build'] and isinstance(w.first['windows'], list))
    before = {x['id'] for x in w.first['windows']}
    pid = desk('-s', name, 'run', '--', *kitty, '--title', 'pushed', 'sleep', '60').strip()
    window = desk('-s', name, 'wait', 'window', 'pushed', '--timeout', 5).strip()
    w.until('watch reports a new window', lambda s: any(str(x['id']) == window for x in s['windows']))
    check('wait finds the new window', int(window) not in before)

    late = desk('-s', name, 'wait-window', 'no-such-app', '--timeout', .3, ok=False)
    check('a wait that times out names the open windows', 'no-such-app' in late and 'pushed' in late)
    check('wait gone says what is still open', 'pushed' in desk('-s', name, 'wait', 'gone', 'pushed', '--timeout', .3, ok=False))
    check('wait exit says it still runs', 'still running' in desk('-s', name, 'wait', 'exit', pid, '--timeout', .3, ok=False))
    check('wait exit refuses a foreign process', 'not a process' in desk('-s', name, 'wait', 'exit', os.getpid(), ok=False))
    check('wait refuses an unknown condition', 'usage' in desk('-s', name, 'wait', 'nothing', ok=False))

    # Killed from outside, well after the last command: only the exit itself can announce it.
    time.sleep(1.2)
    delays = []
    for _ in range(3):
        p = desk('-s', name, 'run', '--', 'sleep', '60').strip()
        time.sleep(.7)
        at = time.monotonic()
        os.kill(int(p), signal.SIGTERM)
        seen = w.until('watch reports an exit', lambda s: any(str(x['pid']) == p and x['exit'] == -15 for x in s['processes']))
        delays.append(seen - at)
    check(f'exits arrive at once, not on the 1 s tick ({max(delays):.3f} s)', max(delays) < .25)

    waiting = subprocess.Popen([DESK, '-s', name, 'wait', 'gone', window, '--timeout', '5'], env=ENV)
    os.killpg(int(pid), signal.SIGTERM)
    check('wait gone returns when the window closes', waiting.wait(6) == 0)
    w.until('watch reports the closed window', lambda s: all(str(x['id']) != window for x in s['windows']))
    desk('-s', name, 'wait', 'exit', pid, '--timeout', 5)

    claim = desk('-s', name, 'claim', 'holder').strip().split('=')[1]
    check('wait unclaimed names the holder', 'holder' in desk('-s', name, 'wait', 'unclaimed', '--timeout', .3, ok=False))
    while not w.lines.empty():
        w.lines.get()
    time.sleep(2.3)
    check('a claim counting down is not a change', w.lines.qsize() <= 1)
    waiting = subprocess.Popen([DESK, '-s', name, 'wait', 'unclaimed', '--timeout', '5'], env=ENV)
    desk('-s', name, 'unclaim', AGENT_DESK_CLAIM=claim)
    check('wait unclaimed returns on release', waiting.wait(6) == 0)
    desk('-s', name, 'pause')
    check('wait resumed says it is paused', 'paused' in desk('-s', name, 'wait', 'resumed', '--timeout', .3, ok=False))
    desk('-s', name, 'resume')
    desk('-s', name, 'wait', 'resumed', '--timeout', 2)

    # Clients that never read or that vanish must not hold up the supervisor.
    stuck = []
    for _ in range(20):
        c = socket.socket(socket.AF_UNIX)
        c.connect(str(BASE / 'sessions' / name / 'control.sock'))
        c.sendall(b'{"command":"watch","args":[]}\n')
        stuck.append(c)
    for c in stuck[:10]:
        c.close()
    at = time.monotonic()
    for _ in range(40):
        desk('-s', name, 'key', 'Shift_L')  # logged, so every one is a push
        desk('-s', name, 'release')
    check('unread and vanished watchers do not slow commands', time.monotonic() - at < 4)
    talker = stuck[-1]
    talker.setblocking(False)
    try:
        while True:
            talker.send(b'x' * 65536)
    except OSError:
        pass
    check('a watcher that talks is dropped, not listened to', status(name)['running'])
    for c in stuck:
        c.close()

    sup = json.loads((BASE / 'sessions' / name / 'supervisor.json').read_text())['pid']
    ticks = lambda: sum(int(x) for x in Path(f'/proc/{sup}/stat').read_text().rsplit(')', 1)[1].split()[11:13])
    t = ticks()
    time.sleep(2)
    check('an idle supervisor does not spin', ticks() - t <= 5)
    return w


def check_look(name, kitty, tmp):
    """`look` against `shot`: the same pixels, only sooner and smaller."""
    s = ('-s', name)
    window = desk(*s, 'run', '--wait-window', 'looked-at', '--', *kitty, '--title', 'looked-at', 'cat').split()
    whole, part, shot = tmp / 'whole.png', tmp / 'part.png', tmp / 'shot.png'
    first = desk(*s, 'look', whole)
    check('look shows the screen and the windows', 'settled' in first and 'looked-at' in first and whole.exists())
    check('looking again says nothing changed', desk(*s, 'look', part).startswith('no change') and not part.exists())
    for i in range(5):
        desk(*s, 'type', '--', f'line {i} of text')
        desk(*s, 'key', 'Return')
        desk(*s, 'look', whole, '--full')
        desk(*s, 'shot', shot)
        desk('compare', whole, shot, '--tolerance', 0, '--level', 0)
    print('ok look sees what shot sees, right after input')
    desk(*s, 'type', '--', 'Findable words')
    said = desk(*s, 'look', part)
    x, y = map(int, said.split('image + ')[1].split()[:2])
    size = part.read_bytes()[16:24]
    w, h = int.from_bytes(size[:4], 'big'), int.from_bytes(size[4:], 'big')
    desk(*s, 'shot', '--region', x, y, w, h, shot)
    desk('compare', part, shot, '--tolerance', 0, '--level', 0)
    lost = desk(*s, 'look', tmp / 'no-such-dir/x.png', '--full', ok=False)
    desk(*s, 'type', '--', ' more')
    desk(*s, 'look', tmp / 'no-such-dir/x.png', ok=False)
    check('a look that could not be written is not remembered', 'what changed' in desk(*s, 'look', part) and lost)
    claim = desk(*s, 'claim', 'actor').strip().split('=')[1]
    desk(*s, 'type', '--', ' seen by both', AGENT_DESK_CLAIM=claim)
    desk(*s, 'look', shot)
    check("a bystander's look does not use up the agent's", 'what changed' in desk(*s, 'look', shot, AGENT_DESK_CLAIM=claim))
    desk(*s, 'unclaim', AGENT_DESK_CLAIM=claim)
    desk(*s, 'look', shot)
    check('look refuses one path for two sessions', 'would write one file' in desk('-s', f'{A},{B}', 'look', part, ok=False))
    check('an infinite timeout is refused', 'invalid number' in desk(*s, 'look', '--timeout', 'inf', ok=False))
    check('a change is cropped, and its origin is right', w * h < 1000 * 700 / 4)
    desk(*s, 'key', 'Return')
    refused = desk(*s, 'click', '--text', 'of text', ok=False)
    check('click --text refuses several matches', 'times, at' in refused)
    check('click X Y moves there first', desk(*s, 'click', 'right', 200, 150).strip() == 'clicked right at 200 150')
    check('click still refuses nonsense', 'click takes' in desk(*s, 'click', 'left', 'right', ok=False))
    desk(*s, 'kill', window[0])
    desk(*s, 'wait', 'gone', window[1])


FORM = """
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import GLib, Gtk
w = Gtk.Window(title='native-form')
b = Gtk.Box(orientation=1)
w.add(b)
def add(x, name=None):
    if name:
        x.get_accessible().set_name(name)
    b.add(x)
    return x
city = add(Gtk.Entry(), 'City')
add(Gtk.Entry(visibility=False), 'Login')
agree = add(Gtk.CheckButton(label='Agree'))
count = add(Gtk.SpinButton.new_with_range(0, 50, 1), 'Count')
out = add(Gtk.Button(label='Output'))
save = add(Gtk.Button(label='Save'))
save.connect('clicked', lambda _: out.set_label(f'saved {city.get_text()} {agree.get_active()} {count.get_value():g}'))
wipe = add(Gtk.Button(label='Delete everything'))
wipe.connect('clicked', lambda _: out.set_label('deleted'))
ask = add(Gtk.Button(label='Ask'))
def dialog(_):
    d = Gtk.MessageDialog(transient_for=w, buttons=Gtk.ButtonsType.OK, text='Sure?')
    d.run()
    d.destroy()
ask.connect('clicked', dialog)
def twin(says):
    x = add(Gtk.Button(label='Twin'))
    x.connect('clicked', lambda _: out.set_label(says))
    return x
first = twin('first twin')
twin('second twin')
def insert(_):
    b.reorder_child(twin('new twin'), b.get_children().index(first))
    w.show_all()
add(Gtk.Button(label='Insert')).connect('clicked', insert)
add(Gtk.Button(label='Take out')).connect('clicked', lambda _: b.remove(first))
add(Gtk.Button(label='Later')).connect('clicked', lambda _: GLib.timeout_add(1200, lambda: out.set_label('renamed')))
add(Gtk.Button(label='Off')).set_sensitive(False)
w.show_all()
Gtk.main()
"""


# The helper as the session runs it, but its press finds the app stopped.
HANG = """
import os, signal, sys, gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi
send = Atspi.Action.do_action
def hang(*what):
    os.kill(int(pid), signal.SIGSTOP)
    return send(*what)
Atspi.Action.do_action = hang
helper, pid = sys.argv.pop(1), sys.argv.pop(1)
sys.argv[0] = helper
sys.path.insert(0, os.path.dirname(helper))
exec(compile(open(helper).read(), helper, 'exec'))
"""


def code(*args, **env):
    p = subprocess.run([DESK, *map(str, args)], capture_output=True, text=True, env=ENV | env, timeout=60)
    return p.returncode, p.stdout + p.stderr


def check_do(name, kitty, tmp):
    s = ('-s', name)
    pid, window = desk(*s, 'run', '--wait-window', 'batched', '--', *kitty, '--title', 'batched', 'cat').split()
    desk(*s, 'look')
    said = desk(*s, 'do', 'click', 300, 200, ',', 'type', '--', 'a, b', ',', 'key', 'Return')
    check('do runs its steps and shows the result', 'clicked left' in said and 'what changed' in said)
    check('a comma inside an argument is text', 'a, b' in desk(*s, 'text', pid))
    c, said = code(*s, 'do', 'type', '--', 'first', ',', 'wait', 'window', 'never', '--timeout', '.2', ',', 'type', '--', 'second')
    check('do stops at the first failure and says what is left', c == 1 and 'step 2 of 3' in said and 'not run: type -- second' in said)
    until('and did not run the rest', lambda: 'first' in desk(*s, 'text', pid) and 'second' not in desk(*s, 'text', pid))
    said = desk(*s, 'do', 'claim', 'batch', ',', 'move', 5, 5, ',', 'unclaim')
    check('a claim holds for the steps after it', 'stopped' not in said and not status(name)['claim'])
    check('do refuses an empty step', 'lone comma' in desk(*s, 'do', 'look', ',', ok=False))

    # Something else changes the spot between a look and the click.
    fifo = tmp / 'late'
    os.mkfifo(fifo)
    late = desk(*s, 'run', '--wait-window', 'late', '--', *kitty, '--title', 'late', 'sh', '-c', f"cat {fifo}; sleep 60").split()
    where = next(w for w in status(name)['windows'] if str(w['id']) == late[1])
    x, y = where['x'] + 100, where['y'] + 100
    desk(*s, 'look')
    check('an unchanged spot is clicked', code(*s, 'click', x, y)[0] == 0)
    desk(*s, 'look')
    # Neither a refused command nor the clipboard makes the change the agent's own.
    desk(*s, 'pause')
    check('a paused desktop takes no click', 'paused' in desk(*s, 'click', x, y, ok=False))
    desk(*s, 'resume')
    desk(*s, 'clip', 'set', '--', 'x')
    fifo.write_text('\033[41m\033[2J')
    time.sleep(.4)
    c, said = code(*s, 'click', x, y)
    check('a spot that changed since the look is not', c == 3 and 'changed since' in said)
    check('unless forced', code(*s, 'click', x, y, '--force')[0] == 0)
    for p in (pid, late[0]):
        desk(*s, 'kill', p)
        desk(*s, 'wait', 'exit', p)


def numbers(said, text):
    """The numbers of the lines about this control, in `controls`, a report or an error."""
    return [n for x in said.splitlines() if text in x for n in x.split()[:2] if n.isdigit()] or ['none']


def check_native(name, kitty, tmp):
    s = ('-s', name)
    (tmp / 'form.py').write_text(FORM)
    pid = desk(*s, 'run', '--wait-window', 'native-form', '--', '/usr/bin/python3', tmp / 'form.py').split()[0]
    # Everything below happens behind this window: no pointer or pixel could reach the form.
    term = desk(*s, 'run', '--wait-window', 'in-front', '--', *kitty, '--title', 'in-front', 'sh', '-c', 'echo "exact  Il1|O0 text"; cat').split()
    until('controls lists the form', lambda: "'City'" in desk(*s, 'controls'))
    said = desk(*s, 'controls')
    check('controls names roles and leaves out disabled ones', "check box 'Agree'" in said and "'Off'" not in said)
    said = desk(*s, 'fill', 'City=Málaga = 1', 'Agree=on', 'Count=7')
    check('fill reads every field back', "'Málaga = 1'" in said and "Agree = 'on'" in said and "Count = '7'" in said)
    check('press reports what changed', 'saved Málaga = 1 True 7' in desk(*s, 'press', 'Save'))
    said = desk(*s, 'controls', '--find', 'save')
    number = next(x.split()[0] for x in said.splitlines() if "'Save'" in x)
    check('press takes a number', "click" in desk(*s, 'press', number))
    c, said = code(*s, 'press', 'Delete everything')
    check('a destructive press needs --confirmed', c == 4 and 'deleted' not in desk(*s, 'controls'))
    check('and works with it', 'deleted' in desk(*s, 'press', 'Delete everything', '--confirmed'))
    c, said = code(*s, 'fill', 'Login=hunter2')
    check('a secret field is never filled', c == 4 and 'hunter2' not in said)
    c, said = code(*s, 'press', 'Twin')
    check('an ambiguous name is refused', c == 3 and '2 controls' in said)
    twins = numbers(said, "button 'Twin'")
    check('and its matches are numbered', len(twins) == 2 and 'second twin' in code(*s, 'press', twins[1])[1])

    said = desk(*s, 'controls')
    twins, save = numbers(said, "'Twin'"), numbers(said, "'Save'")[0]
    said = desk(*s, 'press', 'Insert')
    new = numbers(said, "+ ")[0]
    check('a report numbers what is new', 'new twin' in code(*s, 'press', new)[1])
    said = code(*s, 'press', twins[0])[1]
    check('a number stays with its control when a twin appears before it', 'first twin' in said)
    out = numbers(said, 'first twin')[0]
    said = desk(*s, 'controls')
    check('listing again renumbers nothing', numbers(said, "'Twin'") == [new, *twins] and numbers(said, "'Save'") == [save])
    check('nor does a list of some', numbers(desk(*s, 'controls', '--find', 'save'), "'Save'") == [save])
    check('an old number still presses its own control', "click button 'Save'" in code(*s, 'press', save)[1])
    check('a report numbers what changed, and a new name keeps the number', out.isdigit() and numbers(code(*s, 'press', twins[1])[1], "~ ") == [out])
    desk(*s, 'press', 'Take out')
    c, said = code(*s, 'press', twins[0])
    check('the number of a removed control is refused', c == 3 and 'gone' in said)
    desk(*s, 'press', 'Later')
    until('a control changes its name unseen', lambda: '"renamed"' in desk(*s, 'a11y', 'tree', '--depth', 8))
    c, said = code(*s, 'press', out)
    check('its number is refused until it was listed', c == 3 and 'is now' in said)
    check('and then works', out in numbers(desk(*s, 'controls'), "'renamed'") and code(*s, 'press', out)[0] == 0)
    check('a missing name is refused', code(*s, 'press', 'Nowhere')[0] == 3)
    c, said = code(*s, 'fill', 'City=x', 'Nowhere=y')
    check('fill changes nothing if one field is missing', c == 3 and 'Málaga' in desk(*s, 'controls'))
    # The app hangs right as the press is sent, and gets to it later.
    desk(*s, 'fill', 'City=late')
    env = dict(x.split('=', 1) for x in Path(f'/proc/{pid}/environ').read_text().split('\0') if '=' in x)
    try:
        said = subprocess.run(['/usr/bin/python3', '-c', HANG, next(BASE.rglob('helpers/a11y.py')), pid, 'press', 'Save'],
                              env=env, capture_output=True, text=True, timeout=30).stdout
    finally:
        os.kill(int(pid), signal.SIGCONT)
    check('a press without an answer says it may have happened', 'may have happened' in said and 'before repeating' in said)
    check('and does not call the controls of a hung app gone', 'does not answer' in said and '\n- ' not in said)
    until('as it did', lambda: "'saved late" in desk(*s, 'controls'))
    at = time.monotonic()
    said = desk(*s, 'press', 'Ask')
    check('a press that opens a dialog returns', time.monotonic() - at < 5 and "'OK'" in said)
    c, said = code(*s, 'press', numbers(said, "'OK'")[0])
    check('the new dialog button can be pressed by its number', c == 0 and "click button 'OK'" in said)
    claim = desk(*s, 'claim', 'other').strip().split('=')[1]
    check('a11y only reads', all('apps or tree' in desk(*s, 'a11y', *x, ok=False) for x in (['press', 'Save'], ['--depth', '1', 'fill', 'City=hacked'])))
    check('press and fill respect a claim', 'claimed by' in desk(*s, 'press', 'Save', ok=False) and 'claimed by' in desk(*s, 'fill', 'City=z', ok=False))
    desk(*s, 'unclaim', AGENT_DESK_CLAIM=claim)
    desk(*s, 'pause')
    check('press respects a pause', 'paused' in desk(*s, 'press', 'Save', ok=False))
    desk(*s, 'resume')
    history = (BASE / 'sessions' / name / 'activity.jsonl').read_text()
    check('history has names, never values', 'Filled City, Agree, Count' in history and 'hunter2' not in history)
    last = max(int(x.split()[0]) for x in desk(*s, 'controls', '--all').splitlines() if x[0].isdigit())
    desk(*s, 'kill', pid)
    desk(*s, 'wait', 'exit', pid)
    pid = desk(*s, 'run', '--wait-window', 'native-form', '--', '/usr/bin/python3', tmp / 'form.py').split()[0]
    until('a restarted app is listed', lambda: "'City'" in desk(*s, 'controls'))
    check('with numbers never used before', int(numbers(desk(*s, 'controls'), "'City'")[0]) > last)
    check('and the old numbers are gone', code(*s, 'press', save)[0] == 3)
    until('text reads a terminal exactly', lambda: 'exact  Il1|O0 text' in desk(*s, 'text', term[0]))
    for p in (pid, term[0]):
        desk(*s, 'kill', p)
        desk(*s, 'wait', 'exit', p)
    check('text says when no terminal is open', 'kitty' in desk(*s, 'text', term[0], ok=False))


PAGE = """<title>typing</title><button>Page button</button><br><textarea id=t rows=5 cols=100></textarea>
<script>t.focus(); t.oninput = () => document.title = 'typed ' + [...t.value].length + (t.value == want ? ' right' : ' wrong')
const want = %s</script>"""
TYPED = 'The quick brown fox jumps over the lazy dog. YES 1234567890 !@#$%^&*()_+ {}[]|;:,<>/? λ é ñ ABCDEFGHIJKLM'


def check_run(name, kitty, tmp):
    s = ('-s', name)
    pid = desk(*s, 'run', '--wait-window', 'an-x11', '--', *kitty, '-o', 'linux_display_server=x11', '--title', 'an-x11', 'cat').split()[0]
    desk(*s, 'type', '--', 'Xwayland "Yes" ~42')
    until('an X11 window gets the text typed, not digits', lambda: 'Xwayland "Yes" ~42' in desk(*s, 'text', pid, ok=None))
    check('and refuses what its keyboard lacks', 'clip set' in desk(*s, 'type', '--', 'λ', ok=False))
    other = desk(*s, 'run', '--wait-window', 'beside-it', '--', *kitty, '--title', 'beside-it', 'cat').split()[0]
    desk(*s, 'type', '--', 'λ')
    until('a Wayland window beside it takes any character', lambda: 'λ' in desk(*s, 'text', other, ok=None))
    desk(*s, 'kill', other)
    desk(*s, 'wait', 'exit', other)
    desk(*s, 'kill', pid)
    desk(*s, 'wait', 'exit', pid)

    mark = f'.agent-desk-test-{os.getpid()}'
    script = f'echo new > ~/{mark}; mkdir ~/{mark}.d; ls -A ~ | wc -l; cat /proc/net/dev | wc -l; echo done; cat'
    pid = desk(*s, 'run', '--wait-window', 'try', '--throwaway', '--offline', '--', *kitty, '--title', 'try', 'sh', '-c', script).split()[0]
    until('a throwaway app runs', lambda: 'done' in desk(*s, 'text', pid, ok=None))
    said = desk(*s, 'text', pid).split()
    check('it sees the real home and no network', int(said[0]) > 3 and int(said[1]) == 3)
    check('its writes stay out of the real home', not (Path.home() / mark).exists())
    said = desk(*s, 'changes', pid)
    check('changes lists them', f'added ~/{mark}\n' in said and f'added ~/{mark}.d/\n' in said)
    desk(*s, 'type', '--', 'still typed')
    until('it takes input', lambda: 'still typed' in desk(*s, 'text', pid))
    desk(*s, 'kill', pid)
    desk(*s, 'wait', 'exit', pid)
    script = tmp / 'boxed'
    script.write_text('#!/bin/sh\nexec .grabbit-run app\n')
    script.chmod(0o755)
    check('an app that needs its own sandbox is refused with the reason', 'grabbit' in desk(*s, 'run', '--throwaway', '--', script, ok=False))
    first = desk(*s, 'run', '--throwaway', '--', 'sh', '-c', f'mkdir ~/{mark}; echo old > ~/{mark}/f; chmod 500 ~/{mark}; setsid sleep 987 & sleep 1').strip()
    check('it ends by itself', desk(*s, 'wait', 'exit', first).strip() != '')
    left = subprocess.run(['pgrep', '-f', '^sleep 987$'], capture_output=True, text=True).stdout
    check('and takes its background processes along', not left)
    second = desk(*s, 'run', '--throwaway', '--', 'cat', Path.home() / mark / 'f').strip()
    desk(*s, 'wait', 'exit', second)
    check('the next one starts from the real home', 'nothing changed' in desk(*s, 'changes', second) and 'old' not in desk(*s, 'logs', second))
    named = tmp / 'chrome-notes'
    named.write_text('#!/bin/sh\necho "args: $*"\n')
    named.chmod(0o755)
    app = desk(*s, 'run', '--', named, 'file.txt').strip()
    desk(*s, 'wait', 'exit', app)
    check('only a real Chromium gets another argument', 'args: file.txt' in desk(*s, 'logs', app))
    check('changes needs a throwaway app', 'throwaway' in desk(*s, 'changes', '1', ok=False))


def check_chromium(name, tmp):
    if not shutil.which('chromium'):
        return print('skip chromium is not installed')
    s = ('-s', name)
    (tmp / 'typing.html').write_text(PAGE % json.dumps(TYPED), encoding='utf-8')
    pid = desk(*s, 'run', '--wait-window', 'typing', '--', 'chromium', f'--user-data-dir={tmp}/chromium', '--no-first-run',
               '--no-default-browser-check', f'file://{tmp}/typing.html').split()[0]
    until('controls sees into a Chromium page', lambda: "'Page button'" in desk(*s, 'controls', '--find', 'page'))
    desk(*s, 'type', '--', TYPED)
    until('long text arrives as typed', lambda: f'typed {len(TYPED)} right' in desk(*s, 'windows'))
    desk(*s, 'kill', pid)
    desk(*s, 'wait', 'exit', pid)


BROWSER = """<!doctype html><title>verbs</title><style>
#consent { position: fixed; left: 0; right: 0; top: 0; bottom: 0; background: #ccc; display: none }
.hide { position: absolute; opacity: 0; width: 0; height: 0 } .away { position: absolute; left: -9999px }
.box::before { content: '['; padding-right: 12px } .field { position: relative; width: 200px; height: 30px }
.field > * { position: absolute; inset: 0; box-sizing: border-box } #list { height: 100px; overflow: auto }
#slide { position: fixed; inset: 0; background: #eee; display: none }
.row { height: 30px }</style>
<p id=out>none</p>
<button onclick="say('sent')">Send</button><button onclick="consent.style.display='block'">Cover</button>
<input type=checkbox id=zero class=hide onchange="say('zero ' + checked)"><label for=zero class=box>Zero size</label>
<input type=checkbox id=away class=away onchange="say('away ' + checked)"><label for=away><a href="#terms">Off</a> screen box</label>
<input type=checkbox id=none style="display:none" onchange="say('none ' + checked)"><label for=none>Undrawn</label>
<label style="position:relative"><input type=radio name=r style="width:20px;height:20px" onchange="say('radio ' + checked)"><span
 style="position:absolute;left:0;top:0;width:30px;height:30px;background:#ddd"></span>Wrapped</label>
<div class=field onmousedown="say('combo parent')"><input role=combobox aria-label=Parent style="pointer-events:none"></div>
<div class=field><input role=combobox aria-label=Sibling><div style="background:#eee" onmousedown="say('combo sibling')">Choose</div></div>
<div class=field><button>Save</button><div class=busy style="background:#eee">Loading</div></div>
<a href="second.html" target=_blank>Blank</a><button onclick="open('second.html?w', '', 'width=300,height=300')">Window</button>
<div id=list><button>First row</button><div class=row></div>""" + ''.join(f'<div class=row>row {i}</div>' for i in range(20)) + """</div>
<p style="display:none">Needle text</p><div style="height:3000px"></div><button onclick="say('late')">Late</button><p>A <b>needle</b> text here</p><div style="height:1500px"></div>
<pre>""" + ''.join(f'log {i}\n' for i in range(400)) + """</pre><p>The end</p>
<div id=consent><p>We use cookies</p><button onclick="consent.style.display='none'">Accept</button></div><div id=slide></div>
<script>const say = (t) => { out.textContent = t; };
addEventListener('scroll', () => { slide.style.display = 'block'; setTimeout(() => { slide.style.display = 'none'; }, 200); }, {once: true});</script>"""


def check_browser(name, tmp, binary):
    b = ('-s', name, 'browser')
    (tmp / 'verbs.html').write_text(BROWSER)
    (tmp / 'second.html').write_text('<title>Second page</title><p>two')
    (tmp / 'frame.html').write_text('<title>framed</title><div style="height:80px">above</div><iframe src=verbs.html width=700 height=400></iframe>')
    desk(*b, 'start', '--binary', binary)
    ok = lambda what, value: check(f'{binary}: {what}', value)
    page = lambda: desk(*b, 'js', 'return document.getElementById("out").textContent')
    desk(*b, 'open', tmp / 'verbs.html')

    ok('a passing animation is waited out', code(*b, 'press', 'Late')[0] == 0 and 'late' in page())
    desk(*b, 'scroll', 'top')
    desk(*b, 'press', 'Cover')
    c, said = code(*b, 'press', 'Send')
    ok('a covered button is refused, with what covers it',
       c == 3 and "button 'Send' is covered by div#consent 'We use cookies" in said and 'late' in page())
    desk(*b, 'press', 'Accept')
    ok('and pressed once that is gone', code(*b, 'press', 'Send')[0] == 0 and 'sent' in page())
    c, said = code(*b, 'press', 'Save')
    ok('a busy overlay is not the button', c == 3 and "covered by div.busy 'Loading'" in said)

    for where in ('page', 'frame'):
        if where == 'frame':
            desk(*b, 'open', tmp / 'frame.html')
            desk(*b, 'frame', 0)
        for control, result in (('Zero size', 'zero true'), ('Off screen box', 'away true'), ('Undrawn', 'none true'),
                                ('Wrapped', 'radio true'), ('Parent', 'combo parent'), ('Sibling', 'combo sibling')):
            c, said = code(*b, 'press', control)
            ok(f'{where}: {control!r} takes a real click', c == 0 and result in page())
    desk(*b, 'open', tmp / 'verbs.html')
    c, said = code(*b, 'fill', 'Zero size=on', 'Off screen box=on', 'Wrapped=on')
    ok('fill sets drawn boxes', c == 0 and 'MISMATCH' not in said)

    tabs = desk(*b, 'tabs').count('\n')
    for control, url in (('Blank', 'second.html'), ('Window', 'second.html?w')):
        said = desk(*b, 'press', control)
        line = next((x for x in said.splitlines() if x.startswith('new tab')), '')
        ok(f'{control}: a new tab is reported', f'{url} | Second page (browser tab ' in line and 'verbs' in desk(*b, 'js', 'return document.title'))
        n = line.split()[2].rstrip(':') if line else tabs
        ok(f'{control}: under its own number', url in desk(*b, 'tab', n))
        desk(*b, 'close')
        back = next(x for x in desk(*b, 'tabs').splitlines() if 'verbs' in x)
        desk(*b, 'tab', back.split()[0].rstrip('*'))

    at = lambda what: int(float(desk(*b, 'js', f'return {what}')))
    desk(*b, 'scroll', 'top', ok=None)
    c, said = code(*b, 'scroll', 'down', '--control', 'First row')
    ok('a list scrolls by its control, not the page', c == 0 and 'scrolled div#list down 80 px' in said and at('document.getElementById("list").scrollTop') == 80 and at('scrollY') == 0)
    c, said = code(*b, 'scroll', 'bottom', '--control', 'First row')
    c, said = code(*b, 'scroll', 'down', 2, '--control', 'First row')
    ok('and says when it is at its end', c == 0 and 'nothing moved: div#list is already at the end' in said)
    c, said = code(*b, 'scroll', 'down', 2)
    ok('the page scrolls by pages and says how far', c == 0 and f"scrolled the page down {at('Math.round(scrollY)')} px" in said and at('scrollY - innerHeight * 1.5') > 0)
    desk(*b, 'scroll', 'bottom')
    ok('the end of the page is said', 'nothing moved: the page is already at the end' in desk(*b, 'scroll'))
    for text, find in (('needle TEXT', 'document.querySelector("b")'), ('log 377', None), ('row 15', 'document.getElementById("list").children[17]')):
        c, said = code(*b, 'scroll', '--to', text)
        ok(f'scroll --to {text!r}', c == 0 and 'scrolled ' in said and ' px to' in said)
        ok('it is on screen', at(f'(() => {{ const r = {find}.getBoundingClientRect(); return r.top >= 0 && r.bottom <= innerHeight ? 1 : 0 }})()') if find else
           at("(() => { const t = document.querySelector('pre').firstChild, i = t.data.indexOf('log 377'), r = document.createRange();"
              " r.setStart(t, i); r.setEnd(t, i + 7); const q = r.getBoundingClientRect(); return q.top >= 0 && q.bottom <= innerHeight ? 1 : 0 })()"))
    ok('text in view is left alone', 'nothing moved: already in view' in desk(*b, 'scroll', '--to', 'row 15', ok=None))
    ok('missing text is refused', code(*b, 'scroll', '--to', 'no such words')[0] == 3)
    ok('nonsense is a usage error', code(*b, 'scroll', 'sideways')[0] == 2 and code(*b, 'scroll', 'top', '--to', 'x')[0] == 2)
    desk(*b, 'stop')


def check_outdated(name, tmp):
    other = tmp / 'agent-desk-other'
    shutil.copy(DESK, other)
    with other.open('ab') as f:
        f.write(b'another build')
    for cmd in ('status', 'start'):
        p = subprocess.run([other, '-s', name, cmd], env=ENV, capture_output=True, text=True)
        check(f'{cmd} from another build warns', p.returncode == 0 and 'still runs the build' in p.stderr)
    p = subprocess.run([other, '-s', name, 'status', '--json'], env=ENV, capture_output=True, text=True)
    check('status --json says outdated', json.loads(p.stdout)['outdated'] is True)
    p = subprocess.run([DESK, '-s', name, 'status'], env=ENV, capture_output=True, text=True)
    check('the same build does not warn', not p.stderr and status(name)['outdated'] is False)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--reach')
    ap.add_argument('--browser', action='store_true', help='also run a Firefox in each session, and the browser verbs')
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
        check('also inside do', '{}' in desk('-s', both, 'do', 'move', 1, 1, ',', 'shot', '/tmp/x.png', ok=False))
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
            for binary in ('firefox', 'chromium'):
                if shutil.which(binary) and (binary == 'firefox' or shutil.which('chromedriver')):
                    check_browser(A, tmp, binary)
                else:
                    print(f'skipped {binary}: not installed')

        w = check_watch(A, kitty)
        check_look(A, kitty, tmp)
        check_do(A, kitty, tmp)
        check_native(A, kitty, tmp)
        check_run(A, kitty, tmp)
        if opt.browser:
            check_chromium(A, tmp)
        check_outdated(A, tmp)

        check('remove refuses a running session', 'running' in desk('-s', A, 'remove', ok=False))
        desk('-s', A, 'stop')
        w.until('watch ends with the session', lambda s: s['running'] is False)
        check('and exits 0', w.p.wait(5) == 0)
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
