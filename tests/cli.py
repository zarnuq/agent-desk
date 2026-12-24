#!/usr/bin/python3
"""The command line and what agents do with it: usage errors, keys, clicks, clipboard,
history, claims by name, step files, app logs.

    python3 tests/cli.py [--reach PATH] [--part NAME[,NAME...]] [--jobs N]

Same rules as sessions.py: private sessions only, never a running desktop.
"""
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import time

from harness import A, B, BASE, DESK, ENV, KITTY, check, desk, main, raw, status, until


def code(*args, stdin=None, **env):
    p = subprocess.run([DESK, *map(str, args)], capture_output=True, text=True, env=ENV | env, timeout=60, input=stdin)
    return p.returncode, p.stdout + p.stderr


def desktop():
    desk('-s', A, 'start', '--width', 1000, '--height', 700)
    return '-s', A


def part_usage(tmp, reach):
    """Nothing typed wrong may act, and it must say what was meant. No session needed."""
    listing = desk('--help')
    names = [m[1] for m in re.finditer(r'^  ([a-z][a-z0-9-]+)(?= )', listing, re.M)]
    check('help lists the commands', len(names) > 55 and {'start', 'shot', 'do', 'browser'} <= set(names))
    for name in names:
        c, said = code(name, '--help')
        if c or 'usage' not in said.lower():
            raise AssertionError(f'{name} --help: exit {c}\n{said}')
    check('every command explains itself and does nothing', not (BASE / 'control.sock').exists())
    check('a desktop that never was has no history', all(code('-s', 'nope', c)[0] == 1 for c in ('history', 'opened')))
    # No session runs, so exit 2 (typed wrong) shows it was refused before it was sent.
    for args, hint in (
        (['stop', 'fix-42'], '-s fix-42 stop'), (['key', 'dead_acute'], 'on no US keyboard'), (['shot', '--desktop', '10'], '1 to 9'), (['stop', '--now'], '--now'), (['status', 'x'], 'takes nothing'), (['release', 'x'], 'takes nothing'),
        (['wndows'], 'windows'), (['screenshot'], 'shot'), (['shot', '--windw', '1'], '--window'), (['shot', 'a', 'b'], 'not "b"'),
        (['click', 'left', 'right'], 'click takes'), (['click', '--double', '--triple'], 'combined'), (['move', '1'], 'X Y'), (['type'], 'TEXT'),
        (['ask', 'x', '--wait', '--timeout', '-1'], 'seconds'), (['ask', ''], 'some text'), (['mouse', '1', '1'], 'move'), (['open', 'https://x.test'], 'browser open'), (['status', '--session', 'x'], '--session NAME status'), (['wait-idle', '--timeout', 'nan'], 'seconds'), (['wait', 'forever'], 'wait takes'), (['wait', 'idle'], 'wait-idle'), (['click', 'Save'], '--text Save'), (['key', 'ctrl', 'c'], 'ctrl+c'), (['key', 'ctrl-c'], 'ctrl+c'), (['shot', 'x.webp'], '.png'), (['look', 'x'], '.png'),
        (['shot', '--desktop', 'x'], 'whole number'), (['focus', 'kitty'], 'whole number'), (['compare', 'a', 'b', '--level', '300'], '255'), (['do', 'move', '1', '1', ',', 'click', 'Save'], 'nothing was run'),
        (['shot', '--window', '1', '--region', '0', '0', '1', '1', 'x.png'], 'combined'), (['do'], 'lone comma'), (['do', 'move', '1', '1', ',', 'tpye'], 'type'),
        (['clip', 'set'], 'clip takes'), (['clip', 'get', '--file', 'x'], 'clip takes'), (['record', 'x.mp4'], 'record takes'), (['logs', 'x'], 'PID'),
        (['--as', 'Bad Name', 'click', '1', '1'], '--as takes'), (['-s', 'a,a', 'status'], 'twice'), (['completions', 'fish'], 'zsh'), (['_serve'], 'own'),
        (['history', '-3'], 'number'), (['diff', 'a', 'a'], 'different'), (['run', '--timeout', '3', '--', 'x'], '--wait-window'),
    ):
        c, said = code(*args)
        if c != 2 or hint not in said:
            raise AssertionError(f'{args}: exit {c}, wanted {hint!r}\n{said}')
    print('ok a command typed wrong is refused with a hint, exit 2')
    check('a stopped desktop says how to start it', all('agent-desk start' in code(*a)[1] for a in (['windows'], ['click', '1', '1'], ['text'], ['ocr'], ['find-text', 'x'], ['wait-idle'], ['look'], ['wait', 'text', 'x'])))
    c, said = code('do', 'move', '1', '1')
    check('and `do` says so once', c == 1 and said.count('stopped; run') == 1)
    check('and the named one by name', f'-s {A} start' in code('-s', A, 'windows')[1])
    check('help browser lists its verbs', 'viewport' in desk('help', 'browser'))
    readme = (Path(__file__).parent.parent / 'README.md').read_text()
    check('the README has every command', not (missing := [n for n in names if not re.search(rf'^\| [^|]*\b{n}\b', readme, re.M)]) or print(missing))
    check('--version names the build', re.fullmatch(r'agent-desk [\d.]+ \(build [0-9a-f]{12}\)\n', desk('--version')))
    zsh = subprocess.run(['zsh', '-fc', 'autoload -Uz compinit; compinit -D; eval "$(cat)"; whence -w _agent-desk'], input=desk('completions', 'zsh'), capture_output=True, text=True)
    check('zsh accepts the completions', 'function' in zsh.stdout and not zsh.stderr)
    c, said = code('doctor')
    check('doctor names what is missing or passes', (c == 0) == ('MISSING' not in said) and 'river' in said and 'tesseract' in said)


# F6 opens a second field, but only after a while, as LibreOffice and VS Code do.
LATE = '''import gi, sys
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib, Gdk
w = Gtk.Window(title='late'); box = Gtk.VBox(); first = Gtk.Entry(); w.add(box); box.add(first)
def save(e): open(sys.argv[1] + ('.first' if e is first else '.second'), 'w').write(e.get_text())
def second():
    e = Gtk.Entry(); e.set_size_request(300, 300); e.connect('changed', save); box.add(e); e.show(); e.grab_focus()
first.connect('changed', save)
w.connect('key-press-event', lambda _, ev: ev.keyval == Gdk.KEY_F6 and bool(GLib.timeout_add(250, second)))
w.connect('destroy', Gtk.main_quit); w.show_all(); Gtk.main()
'''
KEYS = '''import os, sys, tty
tty.setraw(0); os.write(1, b'\\x1b[>1u')
with open(sys.argv[1], 'wb', buffering=0) as f:
    while True: f.write(os.read(0, 4096).replace(b'\\x1b', b'^') + b'\\n')
'''
MOUSE = '''import gi, sys
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, Gdk
out = open(sys.argv[1], 'w', buffering=1)
w = Gtk.Window(title='mouse'); e = Gtk.EventBox(); w.add(e); e.add_events(Gdk.EventMask.ALL_EVENTS_MASK)
kinds = {Gdk.EventType.BUTTON_PRESS: 'press', Gdk.EventType._2BUTTON_PRESS: 'double', Gdk.EventType._3BUTTON_PRESS: 'triple'}
def on(_, ev): open(sys.argv[1] + '.at', 'w').write(f'{round(ev.x)} {round(ev.y)}'); out.write(f"{kinds[ev.type]} {ev.button} {Gtk.accelerator_get_label(0, ev.state & Gtk.accelerator_get_default_mod_mask())}\\n")
e.connect('button-press-event', on); w.connect('destroy', Gtk.main_quit); w.show_all(); Gtk.main()
'''


def move_as_person(x, y):
    with socket.socket(socket.AF_UNIX) as c:
        c.connect(str(BASE / 'sessions' / A / 'view.vnc'))
        for reads, says in ((12, b'RFB 003.008\n'), (2, b'\x01'), (4, b'\x01'), (24, bytes([5, 0, *x.to_bytes(2, 'big'), *y.to_bytes(2, 'big')]))):
            c.recv(reads)
            c.sendall(says)
        time.sleep(.3)


def part_input(tmp, reach):
    s = desktop()
    seen = tmp / 'keys'
    (tmp / 'keys.py').write_text(KEYS)
    desk(*s, 'run', '--wait-window', 'rawkeys', '--', *KITTY, '--title', 'rawkeys', 'python3', tmp / 'keys.py', seen)
    until('the key reader is up', seen.exists)
    time.sleep(.2)
    # As the kitty keyboard protocol writes them: code;1+modifiers (shift 1, alt 2, ctrl 4).
    expected = {'Ctrl+C': '^[99;5u', 'ctrl+c': '^[99;5u', 'Ctrl+-': '^[45;5u', 'Ctrl+/': '^[47;5u', 'Alt+?': '^[47;4u', 'pagedown': '^[6~', 'PgUp': '^[5~',
                'enter': '\r', '/': '/', '?': '?', '+': '+', 'A': 'A', 'a': 'a', 'Del': '^[3~', 'esc': '^[27u', 'f5': '^[15~', 'Alt+plus': '^[61;4u'}
    for chord, want in expected.items():
        before = seen.stat().st_size
        desk(*s, 'key', chord)
        until(f'{chord} arrives as such', lambda: seen.read_bytes()[before:].decode() == want + '\n')
    before = seen.stat().st_size
    for bad, why in (('é', 'use `type`'), ('Ctrl+', 'plus key'), ('Foo', 'unknown key')):
        check(f'key {bad} says what is wrong', why in desk(*s, 'key', bad, ok=False))
    desk(*s, 'close', status(A)['windows'][0]['id'])

    said = tmp / 'mouse'
    (tmp / 'mouse.py').write_text(MOUSE)
    desk(*s, 'run', '--wait-window', 'mouse', '--', '/usr/bin/python3', tmp / 'mouse.py', said)
    desk(*s, 'wait-idle')
    # Each at a place of its own, or it counts as one more click of the last.
    for args, want in ((['300', '300'], 'press 1 '), (['--double', '400', '300'], 'double 1 '), (['--triple', '500', '300'], 'triple 1 '),
                       (['right', '--with', 'Ctrl+Shift', '600', '300'], 'press 3 Shift+Ctrl'), (['middle'], 'press 2 ')):
        desk(*s, 'click', *args)
        try:
            until(f'click {" ".join(args)}', lambda: said.read_text().splitlines()[-1:] == [want])
        except AssertionError as e:
            raise AssertionError(f'{e}: got {said.read_text().splitlines()}') from None
    # Where the agent last was is not where the pointer is, once a person used the view.
    at = tmp / 'mouse.at'
    desk(*s, 'click', 700, 300)
    until('a click says where', at.exists)
    place = at.read_text()
    at.unlink()
    move_as_person(200, 200)
    desk(*s, 'click', 700, 300, '--force')
    until('one after a person moved the pointer lands there too', lambda: at.exists() and at.read_text() == place)
    check('no key stays held after --with', raw(A, 'status')['ok'] and 'press 1 ' == (desk(*s, 'click', 410, 310), time.sleep(.1), said.read_text().splitlines()[-1])[2])
    for args, why in ((['geometry', 1, 0, 0, 5, 5], 'smaller'), (['focus', 99], 'no window 99'), (['close', 'x'], 'whole number'), (['desktop', 12], '1 to 9'), (['send', 1, 0], '1 to 9')):
        check(f'{args[0]} names the mistake', why in desk(*s, *args, ok=False))


def part_clip(tmp, reach):
    s = desktop()
    desk(*s, 'shot', tmp / 'a.png')
    desk(*s, 'clip', 'set', '--file', tmp / 'a.png')
    check('an image is offered as one', desk(*s, 'clip', 'types').split() == ['image/png'])
    desk(*s, 'clip', 'get', '--type', 'image/png', '--out', tmp / 'b.png')
    check('and comes back byte for byte', (tmp / 'a.png').read_bytes() == (tmp / 'b.png').read_bytes())
    check('bytes are not printed as text', '--out' in desk(*s, 'clip', 'get', '--type', 'image/png', ok=False))
    big = os.urandom(3_000_000)
    (tmp / 'big').write_bytes(big)
    desk(*s, 'clip', 'set', '--file', tmp / 'big', '--type', 'application/octet-stream')
    desk(*s, 'clip', 'get', '--type', 'application/octet-stream', '--out', tmp / 'big2')
    check('3 MB fit', (tmp / 'big2').read_bytes() == big)
    long = 'long text \u00e9 ' * 9000
    desk(*s, 'clip', 'set', long)
    check('so does text over 64 KB', desk(*s, 'clip', 'get') == long)
    check('stdin works', code(*s, 'clip', 'set', '--file', '-', stdin='from stdin')[0] == 0 and desk(*s, 'clip', 'get') == 'from stdin')
    desk(*s, 'clip', 'set', '--', '--weird')
    check('text that looks like an option is text', desk(*s, 'clip', 'get') == '--weird')
    pids = [p['pid'] for p in status(A)['processes'] if p['command'] == 'wl-copy' and p['exit'] is None]
    check('copied text is in no command line', pids and all(b'weird' not in open(f'/proc/{pid}/cmdline', 'rb').read() for pid in pids))
    desk(*s, 'clip', 'clear')
    check('clear empties it', 'empty' in desk(*s, 'clip', 'get', ok=False) and desk(*s, 'clip', 'types') == '')
    for _ in range(40):
        desk(*s, 'clip', 'set', 'x')
    time.sleep(.3)
    check('finished helpers are forgotten', len(status(A)['processes']) < 8)


def part_apps(tmp, reach):
    s = desktop()
    failed = desk(*s, 'run', '--', 'sh', '-c', 'echo one; echo two >&2; exit 3').strip()
    check('wait exit gives the code', desk(*s, 'wait', 'exit', failed).strip() == '3')
    check('logs defaults to the newest app', desk(*s, 'logs') == 'one\ntwo\n' == desk(*s, 'logs', failed) and desk(*s, 'logs', '--tail', 1) == 'two\n')
    slow = desk(*s, 'run', '--', 'sh', '-c', 'for i in 1 2 3; do echo $i; sleep .3; done').strip()
    check('logs --follow ends with the app', desk(*s, 'logs', '--follow', slow) == '1\n2\n3\n')
    check('a missing program is named and leaves no log', 'no such program' in desk(*s, 'run', '--', 'no-such-program', ok=False)
          and not (BASE / 'sessions' / A / 'app-new.log').exists())
    alive = desk(*s, 'run', '--', 'sleep', 60).strip()
    listed = {str(p['pid']): p['exit'] for p in json.loads(desk(*s, 'ps', '--json'))}
    check('ps lists apps and nothing else', listed == {failed: 3, slow: 0, alive: None} and 'exited 3' in desk(*s, 'ps'))
    desk(*s, 'kill', alive)
    check('kill refuses what this desktop did not launch', 'not a running app' in desk(*s, 'kill', os.getpid(), ok=False) and 'not a running app' in desk(*s, 'kill', alive, ok=False))
    pid = desk(*s, 'run', '--wait-window', 'build', '--', *KITTY, '--title', 'build', 'sh', '-c', 'sleep .5; echo BUILD OK; sleep 60').split()[0]
    check('a window that was open before is named', 'window 1 was open before' in desk(*s, 'run', '--wait-window', 'build', '--timeout', 1, '--', 'true', ok=False))
    check('text --wait returns the text once it is there', 'BUILD OK' in desk(*s, 'text', pid, '--wait', 'BUILD OK', '--timeout', 5))
    check('and says what is there instead', 'BUILD OK' in desk(*s, 'text', '--wait', 'nope', '--timeout', .3, ok=False))
    for name, kind in (('a.jpg', b'\xff\xd8'), ('a.png', b'\x89PNG'), ('a.ppm', b'P6')):
        desk(*s, 'shot', tmp / name)
        check(f'shot writes {name} as what it says', (tmp / name).read_bytes().startswith(kind))
    check('shot refuses what it cannot write', '.webp' in desk(*s, 'shot', tmp / 'a.webp', ok=False) and 'directory' in desk(*s, 'shot', tmp / 'no/a.png', ok=False))
    check('shot without a path prints one', os.path.exists(desk(*s, 'shot').strip()))
    desk(*s, 'shot', '--region', 900, 600, 400, 400, tmp / 'r.ppm')
    check('a region is cut to the screen', (tmp / 'r.ppm').read_bytes().split()[1:3] == [b'100', b'100'])
    check('one outside it is refused', 'not on the 1000x700 screen' in desk(*s, 'shot', '--region', 2000, 0, 5, 5, tmp / 'r.png', ok=False))
    check('compare names the missing file', 'gone.png' in desk('compare', tmp / 'a.png', tmp / 'gone.png', ok=False))


def part_openers(tmp, reach):
    """What an app opens is logged: no browser or Obsidian of the person's may start here."""
    s = desktop()
    says = tmp / 'says'
    kinds = 'text/html', 'text/markdown', 'x-scheme-handler/https', 'x-scheme-handler/obsidian'
    pid = desk(*s, 'run', '--', 'sh', '-c', f'for t in {" ".join(kinds)}; do gio mime $t | head -1; done > {says}').strip()
    desk(*s, 'wait', 'exit', pid)
    if not says.read_text():
        return print('skip gio is not installed')
    # Only once every type is known to be covered: a miss would start the real thing.
    check('GTK apps find the logger as the default app', says.read_text().count('agent-desk-opened.desktop') == len(kinds))
    for n, opener in enumerate(('gio open', 'xdg-open')):
        desk(*s, 'run', '--', 'sh', '-c', f'{opener} https://openers.invalid/{n}')
    until('links are logged whichever way they are opened', lambda: all(f'openers.invalid/{n}' in desk(*s, 'opened') for n in (0, 1)))
    check('and nothing opened', desk(*s, 'windows') == '')
    host = subprocess.run(['gio', 'mime', 'text/html'], capture_output=True, text=True).stdout
    check('outside, nothing changed', 'agent-desk-opened' not in host)


def part_history(tmp, reach):
    """activity.jsonl may be read over a shoulder in the pane: no typed text, no tokens."""
    s = desktop()
    secret = 'hunter2'
    desk(*s, 'type', '--', secret)
    desk(*s, 'key', *secret[:6])
    desk(*s, 'clip', 'set', secret)
    desk(*s, 'run', '--', 'true', f'--token={secret}', secret, f'https://me:{secret}@h.test/page?key={secret}')
    desk(*s, 'run', '--', 'sh', '-c', f'true {secret}')
    desk(*s, 'fill', f'Password={secret}', ok=None)
    desk(*s, 'click', 10, 10)
    text = (BASE / 'sessions' / A / 'activity.jsonl').read_text()
    check('no secret is in the history', secret not in text and secret[:6] not in text)
    said = desk(*s, 'history', 50)
    check('it still says what was done', all(x in said for x in ('Typed 7 characters', 'Pressed 6 keys', 'true https://h.test/page', 'Clicked left at 10, 10', 'Filled Password')))
    check('history N is the last N', len(desk(*s, 'history', 2).splitlines()) == 2 and all(json.loads(x)['t'] for x in desk(*s, 'history', '--json').splitlines()))
    raw(A, 'key', 'NoSuchKey')
    check('a failure carries its reason', 'failed: ' in desk(*s, 'history', 1))


def part_agents(tmp, reach):
    s = desktop()
    one, two = ('-s', A, '--as', 'one'), ('--as', 'two', '-s', A)
    check('--as holds nothing while only looking', desk(*one, 'windows') == '' and status(A)['claim'] is None)
    desk(*one, 'click', 5, 5)
    check('--as claims by acting', status(A)['claim']['name'] == 'one')
    check('others are kept out, by name and without', 'claimed by one' in desk(*two, 'click', 5, 5, ok=False) and 'claimed by one' in desk(*s, 'click', 5, 5, ok=False))
    desk(*one, 'do', 'move', 6, 6, ',', 'click')
    desk('-s', A, 'key', 'a', AGENT_DESK_AS='one')
    check('the token file is private', all(p.stat().st_mode & 0o777 == 0o600 or p.parent.stat().st_mode & 0o777 == 0o700 for p in (BASE / 'sessions' / A).glob('claim-*')))
    check('only the holder can let go', 'only its holder' in desk(*two, 'unclaim', ok=False))
    desk(*one, 'unclaim')
    desk(*two, 'click', 5, 5)
    check('then the next one gets it', status(A)['claim']['name'] == 'two')
    check('the history says who', "agent (two)" in desk(*s, 'history'))
    desk(*two, 'unclaim')
    desk('-s', B, 'start', '--width', 1000, '--height', 700)
    desk('-s', f'{A},{B}', 'click', 5, 5, AGENT_DESK_AS='both')
    check('--as works across sessions', status(A)['claim']['name'] == status(B)['claim']['name'] == 'both')
    p = subprocess.run([DESK, '-s', A, 'start', '--width', '800'], env=ENV, capture_output=True, text=True)
    check('start says when the size is not the one asked for', p.returncode == 0 and '1000x700' in p.stderr)
    check('claim refuses an option as its name', 'claim NAME' in raw(A, 'claim', '--help')['error'])


def part_steps(tmp, reach):
    s = desktop()
    check('typing into nothing is said', 'no window is open' in code(*s, 'type', 'x')[1] and code(*s, 'key', 'Super+1') == (0, ''))
    steps = tmp / 'steps'
    steps.write_text("# type into a terminal\nrun --wait-window kitty -- " + ' '.join(KITTY) + f" sh -c 'cat > {tmp}/typed'\ntype -- \"it's # one, two\"\nkey Return\n")
    desk(*s, 'do', '--file', steps)
    until('steps from a file are carried out', lambda: (tmp / 'typed').exists() and (tmp / 'typed').read_text() == "it's # one, two\n")
    c, said = code(*s, 'do', '--file', '-', stdin='type -- again\nkey Return\n')
    check('and from stdin', c == 0)
    until('in order', lambda: (tmp / 'typed').read_text().endswith('again\n'))
    c, said = code(*s, 'do', 'key', 'x', ',', 'key', 'Return', ',', 'shot', '--windw', 1)
    time.sleep(.2)
    check('a typo in the last step runs none', c == 2 and 'step 3' in said and 'nothing was run' in said and 'x' not in (tmp / 'typed').read_text())
    check('browser steps are checked too', all(code(*s, 'do', 'key', 'x', ',', 'browser', *bad)[0] == 2 for bad in (['clik', 'Save'], ['press'], ['controls', '--limit', 'many'])) and 'x' not in (tmp / 'typed').read_text())
    c, said = code(*s, 'do', 'key', 'Return', ',', 'wait', 'text', 'nowhere at all', '--timeout', '.1', ',', 'key', 'x')
    check('the first that fails ends it, and says what was left', c == 1 and 'stopped at step 2 of 3' in said and 'not run: key x' in said)
    check('`wait SECONDS` just waits', code(*s, 'wait', '.1')[0] == 0)
    (tmp / 'late.py').write_text(LATE)
    desk(*s, 'run', '--wait-window', 'late', '--', '/usr/bin/python3', tmp / 'late.py', tmp / 'field')
    desk(*s, 'wait-idle')
    desk(*s, 'do', 'key', 'F6', ',', 'type', '--', 'hello, you')
    until('what is typed waits for the field a key opens', lambda: (tmp / 'field.second').exists() and (tmp / 'field.second').read_text() == 'hello, you')
    check('and none of it went to the old one', not (tmp / 'field.first').exists())
    began = time.monotonic()
    desk(*s, 'do', *('key a , ' * 20).split(), 'type', '--', 'x')
    check('that costs little', time.monotonic() - began < 2)
    check('a missing file is named', 'nope' in desk(*s, 'do', '--file', tmp / 'nope', ok=False))


PARTS = {n[5:]: f for n, f in list(globals().items()) if n.startswith('part_')}

if __name__ == '__main__':
    main(PARTS)
