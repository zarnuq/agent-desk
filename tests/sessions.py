#!/usr/bin/python3
"""Several sessions at once, on a runtime base of its own: never the running desktop.

    python3 tests/sessions.py [--reach PATH] [--browser] [--part NAME[,NAME...]] [--jobs N]

Each part starts sessions of its own, so they run side by side. AGENT_DESK_BIN
is the binary under test, else this checkout's release build.
"""
import http.server
import json
import os
import re
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import threading
import time

from harness import A, B, BASE, DESK, ENV, KITTY, ROOT, Watch, check, desk, main, on_one, raw, start, status, until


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
    check('wait refuses an unknown condition', 'wait takes' in desk('-s', name, 'wait', 'nothing', ok=False))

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
    desk(*s, 'wait-idle')  # on a busy machine it draws late
    whole, part, shot = tmp / 'whole.png', tmp / 'part.png', tmp / 'shot.png'
    first = desk(*s, 'look', whole)
    check('look shows the screen and the windows', 'settled' in first and 'looked-at' in first and whole.exists())
    check('looking again says nothing changed', desk(*s, 'look', part).startswith('no change') and not part.exists())
    desk(*s, 'move', 300, 300)
    desk(*s, 'look', whole, '--full')
    desk(*s, 'move', 0, 0)
    desk(*s, 'look', part, '--full')
    check('the pointer reaches the corner', ' 0 0 ' in f" {desk('compare', whole, part, '--level', 0, ok=None).split('inside', 1)[-1]} ")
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
    check('an infinite timeout is refused', 'number of seconds' in desk(*s, 'look', '--timeout', 'inf', ok=False))
    check('a change is cropped, and its origin is right', w * h < 1000 * 700 / 4)
    desk(*s, 'key', 'Return')
    refused = desk(*s, 'click', '--text', 'of text', ok=False)
    check('click --text refuses several matches', 'times, at' in refused)
    check('click X Y moves there first', desk(*s, 'click', 'right', 200, 150).strip() == 'clicked right at 200 150')
    check('click still refuses nonsense', 'click takes' in desk(*s, 'click', 'left', 'right', ok=False))
    desk(*s, 'kill', window[0])
    desk(*s, 'wait', 'gone', window[1])


FORM = """
import gi, os, signal
gi.require_version('Atk', '1.0')
gi.require_version('Gtk', '3.0')
from gi.repository import Atk, GLib, Gtk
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
add(Gtk.Label(label='_Postcode:', use_underline=True)).set_mnemonic_widget(add(Gtk.Entry()))
format_ = add(Gtk.Button(label='Use Text Format'))
format_.connect('clicked', lambda _: out.set_label('text it is'))
add(Gtk.Label(label='Size'))
size = Gtk.ComboBoxText()
for x in ('Small', 'Medium', 'Extra large', 'Extra small'):
    size.append_text(x)
b.get_children()[-1].set_mnemonic_widget(add(size))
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
def lossy(_):
    d = Gtk.MessageDialog(transient_for=w, buttons=Gtk.ButtonsType.YES_NO, text='Overwrite notes.txt?')
    d.add_button('Don’t ask…', Gtk.ResponseType.NO)
    out.set_label('answered yes' if d.run() == Gtk.ResponseType.YES else 'answered no')
    d.destroy()
add(Gtk.Button(label='Export')).connect('clicked', lossy)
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
# Hangs as it is pressed.
class Hang(Gtk.ButtonAccessible, Atk.Action):
    def do_do_action(self, _):
        os.kill(os.getpid(), signal.SIGSTOP)
        out.set_label('hung, then saved')
        return True
class HangButton(Gtk.Button):
    pass
HangButton.set_accessible_type(Hang)
add(HangButton(label='Hang'))
add(Gtk.Button(label='Off')).set_sensitive(False)
state = add(Gtk.Label(label='idle'))
rows = add(Gtk.ListBox())
for x in ('Ada', 'Grace'):
    rows.add(Gtk.Label(label=x))
rows.connect('row-selected', lambda _, r: state.set_label(f'chose row {r.get_index()}') if r else None)
long = add(Gtk.ScrolledWindow(min_content_height=60))
inner = Gtk.Box(orientation=1)
long.add(inner)
for i in range(30):
    inner.add(Gtk.Button(label=f'Entry {i}'))
def crash(_):
    print('out of cheese', flush=True)
    os._exit(3)
add(Gtk.Button(label='Crash')).connect('clicked', crash)
w.show_all()
Gtk.main()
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
    said = desk(*s, 'fill', 'postcode=PO1 3AX')
    check('a field without a name goes by its label', "Postcode: = 'PO1 3AX'" in said)
    said = desk(*s, 'fill', 'size=medium')
    check('fill chooses in a drop-down', "Size = 'Medium'" in said)
    said = desk(*s, 'fill', 'Size=small')
    check('an exact choice wins over longer ones, and the drop-down kept its name', "Size = 'Small'" in said)
    c, said = code(*s, 'fill', 'Size=extra')
    check('a choice that fits two is refused with the choices', c == 3 and 'Extra large, Extra small' in said)
    check('press reports what changed', 'saved Málaga = 1 True 7' in desk(*s, 'press', 'Save'))
    said = desk(*s, 'controls', '--find', 'save')
    number = next(x.split()[0] for x in said.splitlines() if "'Save'" in x)
    check('press takes a number', "click" in desk(*s, 'press', number))
    c, said = code(*s, 'press', 'Delete everything')
    check('a destructive press needs --confirmed', c == 4 and 'deleted' not in desk(*s, 'controls'))
    check('a format is no disk to format', 'text it is' in desk(*s, 'press', 'Use Text Format'))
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
    c, said = code(*s, 'fill', 'City=x', 'Count=many')
    check('nor if one value does not fit', c == 2 and 'Málaga' in desk(*s, 'controls', '--find', 'málaga'))
    said = desk(*s, 'press', 'Grace')
    check('a row is selected, and a changed label is told', "~ text 'idle' is now 'chose row 1'" in said and "'Grace' (selected)" in said)
    check('what is scrolled away is listed as such', "'Entry 29' (out of view)" in desk(*s, 'controls', '--find', 'entry 29'))
    c, said = code(*s, 'press', 'entry')
    check('a word that fits many is refused', c == 3 and '30 controls match' in said and '18 more' in said)
    c, said = code(*s, 'press', 'Grac')
    check('and half a word is no name, but is hinted at', c == 3 and 'parts of longer' in said and "'Grace'" in said)
    # The app hangs while it handles the press, and finishes it later.
    try:
        said = code(*s, 'press', 'Hang')[1]
    finally:
        os.kill(int(pid), signal.SIGCONT)
    check('a press that hangs the app says so, and calls no control gone', 'form.py does not answer' in said and '\n- ' not in said)
    until('as it did', lambda: "'hung, then saved'" in desk(*s, 'controls'))
    at = time.monotonic()
    said = desk(*s, 'press', 'Ask')
    check('a press that opens a dialog returns, and says what it asks', time.monotonic() - at < 5 and "'OK'" in said and "opened 'Sure?'" in said)
    said = desk(*s, 'controls')
    c, partly = code(*s, 'press', 'Out')
    check('part of a name is not looked for behind a dialog', c == 3 and 'window in front has none' in partly and "'Output'" not in code(*s, 'press', 'nonsense')[1])
    c, blocked = code(*s, 'press', 'Save')
    check('nothing behind a modal dialog is pressed', c == 3 and "until the dialog 'Information' is answered: 'Sure?'" in blocked and "'OK'" in blocked)
    check('the window in front is listed first', said.index("'OK'") < said.index("'City'") and "'native-form':" in said)
    c, said = code(*s, 'press', numbers(said, "'OK'")[0])
    check('the new dialog button can be pressed by its number', c == 0 and "click button 'OK'" in said)
    check('a dialog that closes is one line', "window 'Information' closed" in said and "- button 'OK'" not in said)
    check('a question comes with its answers', "opened 'Overwrite notes.txt?'" in desk(*s, 'press', 'Export'))
    c, said = code(*s, 'press', 'Yes')
    check('yes to losing something needs --confirmed', c == 4 and 'Overwrite notes.txt?' in said)
    check('no does not', 'answered no' in desk(*s, 'press', 'No'))
    desk(*s, 'press', 'Export')
    check('a name can be typed with a plain apostrophe', code(*s, 'press', "don't ask")[0] == 4)
    check('and with it, yes works', 'answered yes' in desk(*s, 'press', 'Yes', '--confirmed'))
    claim = desk(*s, 'claim', 'other').strip().split('=')[1]
    check('a11y only reads, also when asked past the CLI', all('apps or tree' in raw(name, 'a11y', *x)['error'] for x in (['press', 'Save'], ['--depth', '1', 'fill', 'City=hacked'])))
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
    said = desk(*s, 'press', 'Crash')
    check('a press that ends the app says how', 'form.py ended' in said and f"{pid} exited with 3; its log ends 'out of cheese'" in said)
    until('text reads a terminal exactly', lambda: 'exact  Il1|O0 text' in desk(*s, 'text', term[0]))
    for p in (term[0],):
        desk(*s, 'kill', p)
        desk(*s, 'wait', 'exit', p)
    check('text says when no terminal is open', 'kitty' in desk(*s, 'text', term[0], ok=False))


PAGE = """<title>typing</title><button>Page button</button><br><textarea id=t rows=5 cols=100></textarea>
<script>t.focus(); t.oninput = () => document.title = 'typed ' + [...t.value].length + (t.value == want ? ' right' : ' wrong')
const want = %s</script>"""
TYPED = 'The quick brown fox jumps over the lazy dog. YES 1234567890 !@#$%^&*()_+ {}[]|;:,<>/? λ é ñ ABCDEFGHIJKLM'


def check_run(name, kitty, tmp):
    s = ('-s', name)
    if 'patched 0' in desk('doctor', ok=None):
        early = desk(*s, 'run', '--', '/usr/bin/python3', ROOT / 'patches/river/unmapped-window.py').strip()
        desk(*s, 'wait', 'exit', early, ok=None)
        time.sleep(.3)
        check('a window that closes before it was drawn ends nothing', 'running' in desk(*s, 'status'))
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

    # Never the real ones: every way to start them here finds these first.
    fakes = tmp / 'fakes'
    fakes.mkdir()
    for n in ('firefox', 'waterfox'):
        (fakes / n).write_text('#!/bin/sh\necho "started: $*"\n')
        (fakes / n).chmod(0o755)
    found = ('env', f'PATH={fakes}:/usr/bin')
    for args in ([fakes / 'waterfox'], [*found, 'sh', '-c', 'exec waterfox x'], [fakes / 'firefox', '--profile', tmp / 'p'], ['--throwaway', '--', fakes / 'firefox']):
        app = desk(*s, 'run', *args).strip()
        desk(*s, 'wait', 'exit', app)
        check(f'{args[-1]}: a browser of the user starts', 'started:' in desk(*s, 'logs', app))
    app = desk(*s, 'run', fakes / 'firefox', AGENT_DESK_AS_USER='1').strip()
    desk(*s, 'wait', 'exit', app)
    check('nor is what the user starts from the pane', 'started:' in desk(*s, 'logs', app))


BEHIND = """import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk
w = Gtk.Window(title='behind')
w.add(Gtk.Button(label='Page button'))
w.show_all()
Gtk.main()
"""


def check_chromium(name, tmp):
    if not shutil.which('chromium'):
        return print('skip chromium is not installed')
    s = ('-s', name)
    behind = desk(*s, 'run', '--wait-window', 'behind', '--', '/usr/bin/python3', '-c', BEHIND).split()[0]
    (tmp / 'typing.html').write_text(PAGE % json.dumps(TYPED), encoding='utf-8')
    pid = desk(*s, 'run', '--wait-window', 'typing', '--', 'chromium', f'--user-data-dir={tmp}/chromium', '--no-first-run',
               '--no-default-browser-check', f'file://{tmp}/typing.html').split()[0]
    until('controls sees into a Chromium page', lambda: desk(*s, 'controls', '--find', 'page').count("'Page button'") == 2)
    desk(*s, 'type', '--', TYPED)
    until('long text arrives as typed', lambda: f'typed {len(TYPED)} right' in desk(*s, 'windows'))
    # Chromium never tells the bus that its window is active; Reach knows.
    said = desk(*s, 'controls')
    check('with its window in front, first', said.startswith('Chromium:') and 'shows none' not in said)
    c, said = code(*s, 'press', 'Page button')
    check('and a name that two apps have means the one in front', c == 0 and 'match' not in said)
    desk(*s, 'kill', behind)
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


def part_two(tmp, reach):
    both = f'{A},{B}'
    start(both, reach, tmp)
    pid = json.loads((BASE / 'sessions' / A / 'supervisor.json').read_text())['pid']
    check('the supervisor does not hold the directory start ran in', os.readlink(f'/proc/{pid}/cwd') == str(Path.home()))
    check('sessions lists both, main stopped', [(s['name'], s['running']) for s in json.loads(desk('sessions', '--json'))]
          == [('main', False), (A, True), (B, True)])

    out = {n: tmp / f'{n}.txt' for n in (A, B)}
    until('run starts apps in the caller\'s directory', lambda: all(
        (tmp / f'{n}.pwd').exists() and (tmp / f'{n}.pwd').read_text().strip() == str(tmp) for n in (A, B)))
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
    colours = ['colors.zon'] * (Path(ENV.get('XDG_CONFIG_HOME', Path.home() / '.config')) / 'reach/colors.zon').exists()
    check('of the host Reach config only the colours are copied', config == {n: [*colours, 'config.zon', 'zz-agent-desk.zon'] for n in (A, B)}
          and (BASE / 'sessions' / A / 'config/reach/config.zon').read_text() == (ROOT / 'src/session.zon').read_text())
    desk('-s', B, 'run', '--wait-window', 'rawkeys', '--', *KITTY, '--title', 'rawkeys', 'sh', '-c', f'stty raw -echo; exec cat > {tmp}/raw')
    time.sleep(.3)
    desk('-s', B, 'key', 'Alt+Left', 'Alt+Up')
    until('Alt+arrows reach the app', lambda: (tmp / 'raw').exists() and (tmp / 'raw').read_bytes() == b'\x1b[1;3D\x1b[1;3A')
    desk('-s', B, 'key', 'Super+Shift+p')
    desk('-s', B, 'key', 'Super+Shift+q')
    until('Super+Shift+q closes the window, Super+Shift+p does not quit', lambda: len(status(B)['windows']) == 1 and status(B)['running'])
    desk('-s', B, 'key', 'Super+Tab')
    until('Super+Tab opens a terminal here', lambda: len(status(B)['windows']) == 2)
    desk('-s', B, 'key', 'Super+Shift+2')
    until('Super+Shift+2 sends it to desktop 2', lambda: sorted(w['desktop'] for w in status(B)['windows']) == [1, 2])

    win = status(A)['windows'][0]['id']
    if status(A)['desktop'] and reach:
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
    desk('-s', A, 'stop')
    check('stopping one leaves the other', status(B)['running'] and 'stopped' in desk('-s', A, 'status'))
    desk('-s', 'all', 'shot', '{}.png', cwd=tmp)
    check('-s all with one session still expands {}', not (tmp / '{}.png').exists())


def part_watch(tmp, reach):
    start(A, reach, tmp)
    w = check_watch(A, KITTY)
    check('remove refuses a running session', 'running' in desk('-s', A, 'remove', ok=False))
    desk('-s', A, 'stop')
    w.until('watch ends with the session', lambda s: s['running'] is False)
    check('and exits 0', w.p.wait(5) == 0)
    desk('-s', A, 'remove')
    check('remove forgets it', not (BASE / 'sessions' / A).exists())
    check('main cannot be removed', "can't be removed" in desk('remove', ok=False))


def running(name):
    """Every process with the session's private runtime directory: {pid: command line}."""
    mark, found = f'XDG_RUNTIME_DIR={BASE}/sessions/{name}/session'.encode(), {}
    for p in Path('/proc').glob('[0-9]*'):
        try:
            if mark in (p / 'environ').read_bytes().split(b'\0'):
                found[int(p.name)] = (p / 'cmdline').read_bytes().replace(b'\0', b' ').decode()
        except OSError:
            pass
    return found


def supervisor(name):
    return json.loads((BASE / 'sessions' / name / 'supervisor.json').read_text())['pid']


def part_lifecycle(tmp, reach):
    s = ('-s', A)
    up = lambda: desk(*s, 'start', *(['--reach', reach] if reach else []))
    up()
    # Out of the group in every way there is, and deaf to the request to end.
    deaf = 'import os, signal, time\nif os.fork(): os._exit(0)\nos.setsid()\nif os.fork(): os._exit(0)\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\ntime.sleep(700)'
    for args in (['sh', '-c', 'sleep 700 & exit 0'], ['setsid', '-f', 'sleep', '700'], ['/usr/bin/python3', '-c', deaf]):
        desk(*s, 'wait', 'exit', desk(*s, 'run', '--', *args).strip())
    for _ in range(4):
        desk(*s, 'run', '--', 'sh', '-c', "trap '' TERM; while :; do sleep 1; done")
    until('apps left their groups', lambda: sum('700' in c for c in running(A).values()) == 3)
    at = time.monotonic()
    desk(*s, 'stop')
    check(f'stop ends every one of them, the deaf ones at once ({time.monotonic() - at:.1f} s)', not running(A) and time.monotonic() - at < 9)

    for command in ('stop', 'start'):
        up()
        desk(*s, 'run', '--wait-window', 'kitty', '--', *KITTY, 'cat')
        before = running(A)
        os.kill(supervisor(A), signal.SIGKILL)
        until('a killed supervisor is noticed', lambda: 'supervisor was killed' in desk(*s, 'status'))
        check('and named to who acts', 'supervisor was killed' in desk(*s, 'key', 'a', ok=False))
        at = time.monotonic()
        desk(*s, command)
        check(f'{command} ends what it left ({time.monotonic() - at:.1f} s)', len(before) > 5 and not before.keys() & running(A).keys() and time.monotonic() - at < 6)
    desk(*s, 'stop')

    many = [subprocess.Popen([DESK, *s, 'start'], env=ENV, stdout=subprocess.DEVNULL) for _ in range(10)]
    check('ten starts at once make one desktop', [p.wait(30) for p in many] == [0] * 10 and sum('_init' in c and c.split()[0].endswith('river') for c in running(A).values()) == 1)
    stopping = subprocess.Popen([DESK, *s, 'stop'], env=ENV)
    time.sleep(.02)
    check('a start while it stops waits for that', up() and stopping.wait(20) == 0 and status(A)['running'])
    desk(*s, 'stop')
    starting = subprocess.Popen([DESK, *s, 'start'], env=ENV, stderr=subprocess.PIPE, text=True)
    until('a desktop is starting', lambda: (BASE / 'sessions' / A / 'supervisor.json').exists())
    desk(*s, 'stop')
    check('a stop while it starts holds', 'stopped' in starting.communicate(timeout=20)[1] and desk(*s, 'status') .startswith('stopped') and not running(A))

    up()
    window = desk(*s, 'run', '--wait-window', 'kitty', '--', *KITTY, 'cat').split()
    for server in ('input', 'view'):
        pid = next(p for p, c in running(A).items() if f'{server}.vnc' in c and 'wayvnc' in c)
        os.kill(pid, signal.SIGKILL)
        until(f'another {server} server takes over', lambda: any(p != pid and f'{server}.vnc' in c for p, c in running(A).items()) and status(A)['running'])
    desk(*s, 'type', '--', 'still here')
    until('with the windows and input as before', lambda: 'still here' in desk(*s, 'text', window[0]))
    os.kill(status(A)['reach_pid'], signal.SIGKILL)
    until('a dead window manager is no healthy desktop', lambda: 'unhealthy: Reach' in desk(*s, 'status'))
    check('which every refusal explains', 'Reach' in desk(*s, 'key', 'a', ok=False) and 'Reach' in desk(*s, 'start', ok=False) and 'Reach' in status(A)['problem'])
    desk(*s, 'stop')

    up()
    os.kill(supervisor(A), signal.SIGSTOP)
    check('stop ends a desktop whose supervisor hangs', 'was killed' in desk(*s, 'stop', ok=None) and not running(A) and desk(*s, 'status') == 'stopped\n')

    # `remove` deletes no more than its own: a mount in there can show the user's files.
    desk(*s, 'remove')
    check('nothing of it stays', not (BASE / 'sessions' / A).exists())
    long = BASE / ('x' * 60)
    p = subprocess.run([DESK, 'start'], env=ENV | {'AGENT_DESK_RUNTIME': str(long)}, capture_output=True, text=True)
    check('a runtime path too long for sockets is refused with the limit', p.returncode == 1 and 'bytes at most' in p.stderr and not long.exists())


def part_requests(tmp, reach):
    s = ('-s', A)
    desk(*s, 'start', *(['--reach', reach] if reach else []))

    def call():
        c = socket.socket(socket.AF_UNIX)
        c.settimeout(15)
        c.connect(str(BASE / 'sessions' / A / 'control.sock'))
        return c

    def took():
        at = time.monotonic()
        raw(A, 'status')
        return time.monotonic() - at

    took()
    silent = [call() for _ in range(20)]
    silent[0].sendall(b'{"command":"sta')
    late = took()
    check(f'callers that say nothing hold up nobody ({late:.3f} s)', late < .5)
    slow = silent[1]
    for part in (b'{"command":', b'"status"', b'}'):
        slow.sendall(part)
        time.sleep(.2)
        check('nor does one that talks slowly', took() < .5)
    slow.sendall(b'\n')
    check('which is answered all the same', '"ok":true' in slow.makefile().readline())
    for c in silent:
        c.close()
    for sent, said in ((b'\0\xff garbage', 'line of JSON'), (b'', 'line of JSON'), (b'[1]', '"command"'), (b'{"command":5}', '"command"'), (b'[' * 5000, 'line of JSON'),
                       (b'{"command":"focus","args":"3"}', 'must be a list'), (b'{"command":"nope"}', 'unknown command nope'), (b'x' * 1100000, 'exceeds 1024 KB')):
        c = call()
        try:
            c.sendall(sent + b'\n')
        except OSError:
            pass  # refused before it was all sent
        try:
            answer = json.loads(c.makefile().readline())
            check(f'{sent[:20]} is refused with the reason', not answer['ok'] and said in answer['error'])
        except OSError:
            check('a caller cut short is one that sent too much', len(sent) > 1000000)
    check('and the desktop runs on', status(A)['running'])

    # A bystander's mistakes let go of nothing the holder holds.
    token = desk(*s, 'claim', 'holder').strip().split('=')[1]
    mine = {'AGENT_DESK_CLAIM': token}
    desk(*s, 'key', '--down', 'Shift_L', **mine)
    desk(*s, 'key', 'a', ok=False)
    raw(A, 'nope')
    desk(*s, 'focus', 999, ok=False)
    check('a refused agent does not release the keys of the one at work', 'release held input' in desk(*s, 'type', '--', 'x', ok=False, **mine))
    last = json.loads(desk(*s, 'history', 3, '--json').splitlines()[0])
    check('nor is it in the history as the one at work', 'claimed by holder' in last['error'] and 'by' not in last)
    desk(*s, 'unclaim', **mine)
    for _ in range(5):
        both = [subprocess.Popen([DESK, *s, '--as', 'twin', 'move', '5', '5'], env=ENV, stderr=subprocess.PIPE, text=True) for _ in range(4)]
        check('several first uses of one name at once all pass', [p.wait(10) for p in both] == [0] * 4)
        desk(*s, '--as', 'twin', 'unclaim')
        (BASE / 'sessions' / A / 'claim-twin').unlink()

    deaf = desk(*s, 'run', '--', 'sh', '-c', "trap '' TERM; while :; do sleep 1; done").strip()
    time.sleep(.3)
    kill = subprocess.Popen([DESK, *s, 'kill', deaf], env=ENV)
    time.sleep(.2)
    check('an app that ignores kill holds up nobody', took() < .5 and kill.poll() is None)
    check('and is gone when kill returns', kill.wait(10) == 0 and desk(*s, 'wait', 'exit', deaf).strip() == '-9')
    lost = desk(*s, 'run', '--', 'sh', '-c', 'sleep 701 & exit 0').strip()
    desk(*s, 'wait', 'exit', lost)
    desk(*s, 'kill', lost)
    until('kill reaches the children of an app that has exited', lambda: not any('701' in c for c in running(A).values()))
    check('and then finds nothing more', 'not a running app' in desk(*s, 'kill', lost, ok=False))

    root = BASE / 'sessions' / A
    loud = desk(*s, 'run', '--', 'sh', '-c', 'yes "a line of output" | head -n 2400000; echo the end; sleep 60').strip()
    until('an app that prints without end has its log cut', lambda: 'the end' in desk(*s, 'logs', loud) and (root / f'app-{loud}.log').stat().st_size < 17 << 20)
    check('to whole lines, and says so', (root / f'app-{loud}.log').read_text().splitlines()[0].startswith('[agent-desk cut the start') and set(desk(*s, 'logs', loud).splitlines()) == {'a line of output', 'the end'})

    # What a full disk does: status.json can't be written.
    (root / 'status.json').unlink()
    (root / 'status.json').mkdir()
    (root / 'status.json/x').write_text('')
    raw(A, 'key', 'Shift_L')
    time.sleep(1.3)
    check('a state that cannot be written does not end the desktop', raw(A, 'status')['running'] and 'status.json' in (root / 'supervisor.log').read_text())
    shutil.rmtree(root / 'status.json')
    until('and is written again when it can', lambda: (root / 'status.json').exists() and status(A)['running'])


HOST = {'BROWSER': 'host-browser', 'SSH_AUTH_SOCK': '/host/ssh', 'KITTY_LISTEN_ON': 'unix:/host/kitty', 'TMUX': '/host/tmux', 'AGENT_DESK_AS': 'host-agent',
        'AGENT_DESK_CLAIM': 'aabb', 'AGENT_DESK_AS_USER': '1'}


def part_environment(tmp, reach):
    s = ('-s', A)
    subprocess.run([DESK, *s, 'start', *(['--reach', reach] if reach else [])], env=ENV | HOST, check=True, umask=0o022)
    root = BASE / 'sessions' / A
    services = root / 'session/dbus-1/services'
    services.mkdir(parents=True, exist_ok=True)
    (services / 'test.agentdesk.service').write_text(f"[D-BUS Service]\nName=test.agentdesk\nExec=/bin/sh -c 'env > {tmp}/activated.new; mv {tmp}/activated.new {tmp}/activated'\n")
    ask = lambda name, method: desk(*s, 'wait', 'exit', desk(*s, 'run', '--', 'gdbus', 'call', '--session', '--timeout', '2', '--dest', name, '--object-path', '/', '--method', method).strip())
    ask('org.freedesktop.DBus', 'org.freedesktop.DBus.ReloadConfig')
    ask('test.agentdesk', 'test.agentdesk.Go')
    until('the private bus starts a service', (tmp / 'activated').exists)
    app = desk(*s, 'run', '--', 'sh', '-c', f'env > {tmp}/app.new; echo x > {tmp}/saved; mv {tmp}/app.new {tmp}/app').strip()
    desk(*s, 'wait', 'exit', app)
    for who in ('app', 'activated'):
        env = dict(x.split('=', 1) for x in (tmp / who).read_text().splitlines() if '=' in x)
        shims = env['PATH'].split(':')[0]
        check(f'{who}: nothing of the host comes along', not {k: env[k] for k in HOST if env.get(k) == HOST[k]} and not env.keys() & (HOST.keys() - {'BROWSER'}))
        check(f'{who}: links go to the logger, by path, by BROWSER and by type', env['BROWSER'] == f'{shims}/xdg-open' and 'agent-desk/bin' in shims
              and env['XDG_CURRENT_DESKTOP'].startswith('agent-desk:') and env['XDG_CONFIG_HOME'] == ENV.get('XDG_CONFIG_HOME', str(Path.home() / '.config')))
    check("files an app saves have the caller's permissions", (tmp / 'saved').stat().st_mode & 0o777 == 0o644)
    app = desk(*s, 'run', '--', '/usr/bin/python3', '-m', 'webbrowser', 'https://me:pw@webbrowser.invalid/page?token=hunter2').strip()
    desk(*s, 'wait', 'exit', app)
    until("Python's webbrowser is logged, without what is secret", lambda: 'https://webbrowser.invalid/page\n' in desk(*s, 'opened') and 'hunter2' not in desk(*s, 'opened'))
    offline = desk(*s, 'run', '--offline', '--', 'sh', '-c', 'echo "bus $DBUS_SESSION_BUS_ADDRESS"').strip()
    desk(*s, 'wait', 'exit', offline)
    bus = json.loads((root / 'environment.json').read_text())['DBUS_SESSION_BUS_ADDRESS']
    check("an offline app can't ask the session's bus to go online", 'bus unix:' in desk(*s, 'logs', offline) and bus.split(',')[0] not in desk(*s, 'logs', offline))
    # Started, never written to: a mistake here must not reach the user's own settings.
    dconf = ("gdbus call --session --dest org.freedesktop.DBus --object-path / --method org.freedesktop.DBus.StartServiceByName ca.desrt.dconf 0; "
             "for p in $(pidof dconf-service); do tr '\\0' '\\n' < /proc/$p/environ | grep -E '^XDG_(CONFIG_HOME|RUNTIME_DIR)=' | sort | tr '\\n' ' '; echo; done")
    home = ENV.get('XDG_CONFIG_HOME', str(Path.home() / '.config'))
    for how, where in ([], f'{root}/config'), (['--throwaway'], home):
        pid = desk(*s, 'run', *how, '--', 'sh', '-c', dconf).strip()
        desk(*s, 'wait', 'exit', pid)
        check(f'settings saved by an app go to the {"throwaway home" if how else "session"}', f'XDG_CONFIG_HOME={where} XDG_RUNTIME_DIR={root}/session' in desk(*s, 'logs', pid))

    for how in ([], ['--throwaway'], ['--offline']):
        pid = desk(*s, 'run', *how, '--', 'sh', '-c', dconf.split(';')[0].replace('ca.desrt.dconf', 'org.freedesktop.secrets')).strip()
        desk(*s, 'wait', 'exit', pid, ok=None)
        check(f'the keyring is out of reach {how}', 'exited with status 1' in desk(*s, 'logs', pid) and not any('keyring' in c for c in running(A).values()))

    raw(A, 'key', 'hunter2')
    for keys in (['h'], ['u'], ['Shift+h', 'Shift+u'], ['KP_1', 'KP_2'], ['Ctrl+s', 'Return']):
        desk(*s, 'key', *keys, ok=None)
    said = desk(*s, 'history', 6)
    check('history names no key that writes', 'hunter2' not in said and 'Shift+' not in said and 'KP_' not in said and said.count('Pressed a key') == 3 and 'Pressed Ctrl+s Return' in said)


def part_bridge(tmp, reach):
    """The clipboard under manual control. The host here is a session of its own, never the user's desktop."""
    a = ('-s', A)
    desk(*a, 'start', *(['--reach', reach] if reach else []))
    host = {k: v for k, v in json.loads((BASE / 'sessions' / A / 'environment.json').read_text()).items() if not k.startswith('AGENT_DESK')}
    inner = host | {'AGENT_DESK_RUNTIME': f'{BASE}n'}
    paste = lambda **env: desk('clip', 'get', ok=None, **env) if env else desk(*a, 'clip', 'get', ok=None)
    watchers = lambda: [p for p in Path('/proc').glob('[0-9]*') if b'DST_RT=' in readable(p / 'environ') and str(BASE).encode() in readable(p / 'environ') and b'--watch' in readable(p / 'cmdline')]
    try:
        desk('start', **inner)
        desk('clip', 'set', '--', 'from inside', **inner)
        desk(*a, 'clip', 'set', '--', 'from the host')
        check('without control the clipboards are separate', paste(**inner) == 'from inside')
        desk('view', '--control', **inner)
        until("taking over brings the host's text in", lambda: paste(**inner) == 'from the host')
        time.sleep(1.2)  # the way out opens a second later
        desk('clip', 'set', '--', 'λ copied\n\n', AGENT_DESK_AS_USER='1', **inner)
        until('what is copied inside reaches the host, byte for byte', lambda: paste() == 'λ copied\n\n')
        desk('clip', 'set', '--type', 'image/png', '--file', shot(tmp, a), AGENT_DESK_AS_USER='1', **inner)
        time.sleep(.5)
        check('an image inside leaves the host its text', paste() == 'λ copied\n\n')
        desk('resume', **inner)
        time.sleep(.5)
        check('the host keeps it when control is handed back', paste() == 'λ copied\n\n')
        desk(*a, 'clip', 'set', '--', 'a password')
        time.sleep(.5)
        check('and what it copies then stays there', paste(**inner) != 'a password' and not watchers())
        desk('view', '--control', **inner)
        until('taking over again syncs again', lambda: paste(**inner) == 'a password' and len(watchers()) == 2)
        os.kill(json.loads(Path(f'{BASE}n/supervisor.json').read_text())['pid'], 9)
        until('the bridge ends with a killed supervisor', lambda: not watchers())
    finally:
        desk('stop', ok=None, **inner)
        shutil.rmtree(f'{BASE}n', ignore_errors=True)


def readable(path):
    try:
        return path.read_bytes()
    except OSError:
        return b''


def shot(tmp, session):
    desk(*session, 'shot', tmp / 'screen.png')
    return tmp / 'screen.png'


def part_two_browsers(tmp, reach):
    both = f'{A},{B}'
    start(both, reach, tmp)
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


def check_signed_in(tmp, reach, binary, profiles):
    """A's browser is the user's, open and signed in; B's starts with a copy."""
    class Site(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            signed = 'sid=secret-cookie-77' in self.headers.get('Cookie', '')
            self.send_response(200)
            self.send_header('Content-Type', 'text/html')
            if self.path == '/login':
                self.send_header('Set-Cookie', 'sid=secret-cookie-77; Max-Age=9999; HttpOnly')
                self.send_header('Set-Cookie', 'seen=visible-cookie-88; Max-Age=9999')
            self.end_headers()
            self.wfile.write(f'<title>site</title><p>{"signed in" if signed else "who are you"}</p><p>token ghp_a1B2c3D4e5F6g7H8i9J0k1L2</p>'.encode())

        def log_message(self, *_):
            pass
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Site)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    site = f'http://127.0.0.1:{server.server_port}'
    start(f'{A},{B}', reach, tmp)
    a, b = ('-s', A, 'browser'), ('-s', B, 'browser')
    desk(*a, 'start', '--binary', binary, f'{site}/login')
    desk(*a, 'js', "localStorage.setItem('who', 'user'); return 1")
    theirs = Path(json.loads((BASE / 'sessions' / A / 'browser.json').read_text())['profile'])
    home = tmp / 'home' / profiles
    home.mkdir(parents=True)
    (home / 'installs.ini').write_text(f'[4F96]\nDefault={theirs}\n')
    (theirs / 'logins.json').write_text('{"saved": "passwords"}')
    as_user = {'HOME': str(tmp / 'home')}
    desk(*b, 'start', '--binary', binary, site)
    check('a browser of its own is signed in nowhere', 'who are you' in desk(*b, 'read'))
    # The user's browser writes a cookie within a second or so, and a site's storage within five.
    until('--signed-in: it is, while the user has theirs open', lambda: (desk(*b, 'stop'), desk(*b, 'start', '--signed-in', '--binary', binary, site, **as_user), desk(*b, 'read'))[2].count('signed in'))
    until("with what the site kept", lambda: desk(*b, 'js', "return localStorage.getItem('who')").strip() == '"user"' or (desk(*b, 'stop'), desk(*b, 'start', '--signed-in', '--binary', binary, site, **as_user), False)[2])
    ours = Path(json.loads((BASE / 'sessions' / B / 'browser.json').read_text())['profile'])
    check('in a profile of its own, without saved passwords', ours.name == f'signed-in-{binary}' and not (ours / 'logins.json').exists() and (theirs / 'logins.json').exists())
    said = desk(*b, 'js', 'return document.cookie')
    check('a cookie is not told', 'visible-cookie' not in said and '[hidden cookie]' in said)
    check('nor a key on the page', 'a1B2c3D4' not in desk(*b, 'read') and '[hidden key]' in desk(*b, 'read'))
    check('unless asked for', 'a1B2c3D4' in desk(*b, 'read', AGENT_DESK_SECRET_FIELDS='allow'))
    said = desk(*b, 'start', '--scheme', 'dark')
    check('another start keeps them', 'signed in' in desk(*b, 'read') and f'signed-in-{binary}' in desk(*b, 'status'))
    desk(*b, 'stop')
    desk(*b, 'start', '--binary', binary, site)
    check('and a plain one after it is its own again', 'who are you' in desk(*b, 'read'))
    server.shutdown()


def part_signed_in(binary, profiles):
    def part(tmp, reach):
        if not shutil.which(binary):
            return print(f'skipped {binary}: not installed')
        check_signed_in(tmp, reach, binary, profiles)
    return part


def part_binary(binary):
    def part(tmp, reach):
        if not (shutil.which(binary) and (binary == 'firefox' or shutil.which('chromedriver'))):
            print(f'skipped {binary}: not installed')
            return
        start(A, reach, tmp)
        check_browser(A, tmp, binary)
        if binary == 'chromium':
            check_chromium(A, tmp)
    return part


def check_looks(name, tmp):
    """The window with the keys has a border in the colour of the user's theme."""
    s = ('-s', name)
    windows, whole = lambda: json.loads(desk(*s, 'windows', '--json'))['windows'], status(name)
    check('one window alone fills the desktop', [(w['width'], w['height']) for w in windows()] == [(whole['width'], whole['height'])])
    for title in ('two', 'three'):
        desk(*s, 'run', '--wait-window', title, '--', *KITTY, '--title', title, 'sleep', '1000')
    host = Path(ENV.get('XDG_CONFIG_HOME', Path.home() / '.config')) / 'reach/colors.zon'
    config = host if host.exists() else Path(__file__).parent.parent / 'src/session.zon'
    active, inactive = (bytes.fromhex(re.search(rf'border_{k} = 0x(\w+)', config.read_text())[1]) for k in ('active', 'inactive'))

    def colours(at):
        desk(*s, 'shot', tmp / 'border.png')
        raw = subprocess.run(['ffmpeg', '-v', 'error', '-i', tmp / 'border.png', '-vf', f'crop=1:{whole["height"]}:{at}:0', '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'], capture_output=True, check=True).stdout
        return raw[30:33], raw[-33:-30]
    main = max(windows(), key=lambda w: w['width'] * w['height'])
    edge = main['x'] + main['width'] + 2
    desk(*s, 'focus', main['id'])
    until('the focused window has a border in the colour of the theme', lambda: colours(edge) == (active, active))
    desk(*s, 'focus', next(w['id'] for w in windows() if w['id'] != main['id']))
    until('only along the window that has the keys', lambda: sorted(colours(edge)) == sorted((active, inactive)))


def check_record(name, tmp):
    """The recorder takes a frame only when the screen changes, and here it does not."""
    s, video = ('-s', name), tmp / 'still.mp4'
    length = lambda file: float(subprocess.run(['ffprobe', '-v', 'error', '-show_entries', 'format=duration', '-of', 'csv=p=0', file], capture_output=True, text=True).stdout or 0)
    desk(*s, 'record', 'start', video)
    time.sleep(1.5)
    began = time.monotonic()
    desk(*s, 'record', 'stop')
    took = time.monotonic() - began
    check(f'a still screen ends a recording at once ({took:.2f} s)', took < 1)
    check(f'which is as long as it was ({length(video):.1f} s)', 1.4 < length(video) < 4)
    check('and only once', 'not recording' in desk(*s, 'record', 'stop', ok=False))
    check('no folder for it is said', 'not a directory' in desk(*s, 'record', 'start', tmp / 'none/x.mp4', ok=False))
    check('so is why the recorder will not begin', 'ended at once: ' in desk(*s, 'record', 'start', tmp / 'noformat', ok=False))
    desk(*s, 'record', 'start', tmp / 'killed.mp4')
    pid = next(p['pid'] for p in status(name)['processes'] if p['command'] == 'wf-recorder' and p['exit'] is None)
    os.kill(pid, signal.SIGKILL)
    until('a recorder that died is noticed', lambda: not status(name)['recording'])
    check('and said', 'ended by itself' in desk(*s, 'record', 'stop', ok=False))
    desk(*s, 'record', 'start', tmp / 'last.mp4')
    time.sleep(1.2)
    desk(*s, 'stop')
    check(f'`stop` finishes the file ({length(tmp / "last.mp4"):.1f} s)', length(tmp / 'last.mp4') > 1)


PARTS = {
    'two': part_two,
    'watch': part_watch,
    'lifecycle': part_lifecycle,
    'requests': part_requests,
    'environment': part_environment,
    'bridge': part_bridge,
    'look': on_one(check_look, KITTY),
    'do': on_one(check_do, KITTY),
    'native': on_one(check_native, KITTY),
    'run': on_one(check_run, KITTY),
    'record': on_one(check_record),
    'looks': on_one(check_looks),
    'outdated': on_one(check_outdated),
}
BROWSER_PARTS = {'two-browsers': part_two_browsers, 'signed-in': part_signed_in('firefox', '.mozilla/firefox'), 'signed-in-zen': part_signed_in('zen-browser', '.zen'),
                 'firefox': part_binary('firefox'), 'chromium': part_binary('chromium')}


if __name__ == '__main__':
    main(PARTS, BROWSER_PARTS)
