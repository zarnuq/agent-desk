#!/usr/bin/python3
"""Read and use native apps through AT-SPI, only on the explicit private bus.

controls/press/fill act on the control itself, so they work whatever covers it and need
no coordinates (GTK reports wrong ones on Wayland). A control keeps its number while it
exists; no number is ever used twice in a session. Exit codes as browser.py: 1 failed,
2 usage, 3 not there or not the same any more, 4 refused by a guard.
"""
import argparse
import collections
import json
import os
import re
import sys
import time
import warnings
import gi

gi.require_version('Atspi', '2.0')
from gi.repository import Atspi, GLib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('command', choices=('apps', 'tree', 'controls', 'press', 'fill', '_report'), nargs='?', default='apps')
parser.add_argument('what', nargs='*')
parser.add_argument('--depth', type=int, default=4)
parser.add_argument('--app', help='only this app (part of its name)')
parser.add_argument('--find', help='only controls whose name contains this')
parser.add_argument('--all', action='store_true', help='unnamed and disabled controls too, no limit')
parser.add_argument('--action', help='press: this action instead of the usual one')
parser.add_argument('--confirmed', action='store_true')
args = parser.parse_args()
if not os.environ.get('AT_SPI_BUS_ADDRESS') or not os.environ.get('REACH_AGENT_SOCKET'):
    parser.error('run through agent-desk; private bus and session identity are required')
warnings.simplefilter("ignore", DeprecationWarning)  # get_action_name: its replacement is not in these bindings
Atspi.init()
Atspi.set_timeout(1000, 3000)

State = Atspi.StateType
LIMIT = 120
MAX_NODES = 6000
USUAL = ('click', 'press', 'activate', 'toggle', 'open', 'jump', 'select', 'doDefault', 'showMenu')
CHECKS = ('check box', 'toggle button', 'check menu item', 'switch', 'radio button', 'radio menu item')
# On top of the browser's list: a file manager or an editor loses data in these words.
LOSES = re.compile(r"\b(trash|don.?t save|without saving|overwrite|replace|format|reset|revert|uninstall)\b", re.I)
Control = collections.namedtuple('Control', 'node app pid id role name value states actions')


class Stop(Exception):
    def __init__(self, code, text):
        super().__init__(text)
        self.code = code


def control(node, app, pid):
    """What an agent can use this for, or None."""
    st = node.get_state_set()
    iface = node.get_action_iface()
    actions = [Atspi.Action.get_action_name(node, i) for i in range(Atspi.Action.get_n_actions(node))] if iface else []
    role = node.get_role_name()
    editable = st.contains(State.EDITABLE)
    number = node.get_value_iface() if role in ('spin button', 'slider') else None
    if not (editable or number or actions):
        return None
    name = ' '.join((node.get_name() or node.get_description() or '').split())
    states = [s for s, on in (('focused', st.contains(State.FOCUSED)), ('disabled', not st.contains(State.SENSITIVE)),
                              ('on', role in CHECKS and (st.contains(State.CHECKED) or st.contains(State.PRESSED))),
                              ('selected', st.contains(State.SELECTED)), ('editable', editable)) if on]
    value = None
    if role == 'password text':
        states.append('secret')
    elif number:
        value = f'{Atspi.Value.get_current_value(node):g}'
    elif editable and node.get_text_iface():
        value = Atspi.Text.get_text(node, 0, min(Atspi.Text.get_character_count(node), 200))
    # The app's own name for the object: unlike its place in the tree, it stays when siblings
    # come and go. An app that makes the object anew gets a new number; the old one is gone.
    # zq: a list that reuses one row object for another row keeps the number, which only a
    # changed name gives away; telling rows apart needs their text in refs.
    ref = (pid, node.app.bus_name, node.path)
    return Control(node, app, pid, ref, role, name, value, states, actions)


silent = {}  # pid: app that did not answer
alive = set()  # pids of all apps, --app or not


def controls():
    found, seen = [], 0

    def visit(node, app, pid, path):
        nonlocal seen
        seen += 1
        if seen > MAX_NODES or len(path) > 60 or pid in silent:
            return
        try:
            if len(path) > 1 and not node.get_state_set().contains(State.SHOWING):
                return
            c = control(node, app, pid) if path else None
            if c:
                found.append(c)
            count = node.get_child_count()
            if count < 0 and root.get_child_count() < 0:  # a hung app raises no error here
                silent[pid] = app
            for i in range(min(count, 500)):
                child = node.get_child_at_index(i)
                if child:
                    visit(child, app, pid, path + [i])
        except GLib.Error:  # it went away while being read, or its app hangs
            if len(path) < 2:
                silent[pid] = app

    top = Atspi.get_desktop(0)
    for i in range(top.get_child_count()):
        root = top.get_child_at_index(i)
        if not root:
            continue
        try:
            pid = root.get_process_id()
        except GLib.Error:  # it just quit
            continue
        alive.add(pid)
        name = root.get_name()
        if not name and root.get_child_count() < 0:
            silent[pid] = f'app {pid}'
        elif not args.app or args.app.casefold() in (name or '').casefold():
            visit(root, name or 'app', pid, [])
    return found, seen > MAX_NODES


def line(number, c):
    value = f' = {c.value!r}' if c.value else ''
    states = f' ({", ".join(c.states)})' if c.states else ''
    return f'{number} {c.role} {c.name!r}{value}{states}'


def refs_file():
    return os.path.join(os.environ['AGENT_DESK_RUNTIME'], 'controls.json')


def load_refs():
    try:
        with open(refs_file()) as f:
            data = json.load(f)
    except FileNotFoundError:
        return {'last': 0, 'refs': {}}
    if 'last' not in data:  # from a build that counted from 1 every time
        return {'last': max(map(int, data), default=0), 'refs': {}}
    return data


def number(shown):
    """The number of each, which stays its own; remembers what it is called now. Only for
    controls that are printed: a number is refused once its control is not what was shown."""
    data = load_refs()
    refs = data['refs'] = {n: ref for n, ref in data['refs'].items() if ref[0][0] in alive}
    known = {tuple(ref[0]): n for n, ref in refs.items()}
    numbers = []
    for c in shown:
        if c.id not in known:
            data['last'] += 1
            known[c.id] = str(data['last'])
        refs[known[c.id]] = [c.id, c.role, c.name]
        numbers.append(known[c.id])
    with open(refs_file() + '.tmp', 'w') as f:
        json.dump(data, f)
    os.replace(refs_file() + '.tmp', refs_file())
    return numbers


def show(found, cut):
    """Print them numbered."""
    wanted = [c for c in found if args.all or (c.name or 'editable' in c.states) and 'disabled' not in c.states]
    if args.find:
        wanted = [c for c in wanted if args.find.casefold() in c.name.casefold()]
    shown = wanted if args.all else wanted[:LIMIT]
    app = None
    for n, c in zip(number(shown), shown):
        if (c.app, c.pid) != app:
            app = (c.app, c.pid)
            print(f'{c.app}:')
        print(line(n, c))
    for app in silent.values():
        print(f'{app} does not answer')
    if not shown and not silent:
        print('no controls' + (f' matching {args.find!r}' if args.find else '; the app may not support accessibility: use look'))
    if len(shown) < len(wanted) or cut:
        print(f'… {len(wanted) - len(shown)} more: --find TEXT, --app NAME or --all')


def pick(what, found):
    """The control a number or a name means, or a Stop that says why not."""
    if what.isdigit():
        ref = load_refs()['refs'].get(what)
        if not ref:
            raise Stop(3, f'no control {what}; run controls')
        id, role, name = ref
        c = next((c for c in found if c.id == tuple(id)), None)
        if not c:
            raise Stop(3, f'{what} was {role} {name!r}, which is gone or moved; run controls again')
        if (c.role, c.name) != (role, name):
            raise Stop(3, f'{what} was {role} {name!r} and is now {c.role} {c.name!r}; run controls again')
        return c
    fold = what.casefold()
    exact = [c for c in found if c.name.casefold().rstrip(':') == fold.rstrip(':')]
    some = exact or [c for c in found if fold in c.name.casefold()]
    usable = [c for c in some if 'disabled' not in c.states] or some
    if not usable:
        raise Stop(3, f'no control named {what!r}; run controls')
    if len(usable) > 1:
        rows = '\n'.join(f'  {line(n, c)} in {c.app}' for n, c in zip(number(usable[:12]), usable))
        more = f'\n… {len(usable) - 12} more: controls --find TEXT' if len(usable) > 12 else ''
        raise Stop(3, f'{len(usable)} controls match {what!r}; use a number:\n{rows}{more}')
    return usable[0]


def guard(c):
    from browser import DESTRUCTIVE_RE
    if not args.confirmed and (DESTRUCTIVE_RE.search(c.name) or LOSES.search(c.name)):
        raise Stop(4, f'{c.role} {c.name!r} may lose data, and files here are the real ones. Tell the person what '
                      'would be lost; repeat with --confirmed only after they agree.')
    if 'disabled' in c.states:
        raise Stop(3, f'{c.role} {c.name!r} is disabled')


def key(c):
    return json.dumps(c.id)


def looks(c):
    return [c.role, c.name, c.value, [s for s in c.states if s != 'focused']]


def before_file():
    return os.path.join(os.environ['AGENT_DESK_RUNTIME'], 'controls-before.json')


def report_after(before):
    """Report in a new process: once a press has opened a dialog, GTK answers everybody
    but the connection that pressed."""
    sys.stdout.flush()
    with open(before_file(), 'w') as f:
        json.dump({key(c): looks(c) for c in before}, f)
    os.execv(sys.executable, [sys.executable, os.path.abspath(sys.argv[0]), '_report', *(['--app', args.app] if args.app else [])])


def report():
    """What a press changed: the controls that are new, different or gone."""
    with open(before_file()) as f:
        old = json.load(f)
    os.unlink(before_file())
    changes, until = [], time.monotonic() + .6
    while not changes and time.monotonic() < until:
        time.sleep(.05)
        silent.clear()
        now = {key(c): c for c in controls()[0]}
        hung = [silent[pid] for pid in {json.loads(k)[0] for k in old} if pid in silent]
        if hung:
            print(f'{hung[0]} does not answer; look shows its window')
            return
        for k, c in now.items():
            if old.get(k) != looks(c):
                changes.append((c.name or c.value, '~' if k in old else '+', c))
        for k in old.keys() - now.keys():
            role, name, *_ = old[k]
            changes.append((name, f'- {role} {name!r}', None))
    named = [change for change in changes if change[0]]
    shown = named[:25]
    numbers = iter(number([c for *_, c in shown if c]))
    print('\n'.join([line(f'{text} {next(numbers)}', c) if c else text for _, text, c in shown]
                    or ['no control changed (look shows the rest of the window)']))
    if len(named) > 25:
        print(f'… {len(named) - 25} more changes')


def press(c):
    guard(c)
    action = args.action or next((a for a in USUAL if a in c.actions), None)
    if action not in c.actions:
        raise Stop(3, f'{c.role} {c.name!r} can {", ".join(c.actions) or "do nothing"}; choose with --action')
    try:
        ok = Atspi.Action.do_action(c.node, c.actions.index(action))
    except GLib.Error:
        print(f'{action} {c.role} {c.name!r}: no answer from the app. It may have happened: '
              'look before repeating it')
        return
    if not ok:
        raise Stop(1, f'{c.role} {c.name!r} refused {action}')
    print(f'{action} {c.role} {c.name!r}')


def fill(c, value):
    if 'secret' in c.states or c.role == 'password text':
        raise Stop(4, f'{c.role} {c.name!r} takes a secret; never fill one')
    guard(c)
    if c.role in CHECKS:
        if value.casefold() not in ('on', 'off'):
            raise Stop(2, f'{c.role} {c.name!r} takes on or off')
        if ('on' in c.states) != (value.casefold() == 'on'):
            press(c)
        read = lambda now: 'on' if 'on' in now.states else 'off'
        value = value.casefold()
    elif c.role in ('spin button', 'slider'):
        try:
            value = f'{float(value):g}'
        except ValueError:
            raise Stop(2, f'{c.role} {c.name!r} takes a number') from None
        Atspi.Value.set_current_value(c.node, float(value))
        read = lambda now: now.value
    elif 'editable' in c.states:
        Atspi.EditableText.set_text_contents(c.node, value)
        read = lambda now: Atspi.Text.get_text(now.node, 0, Atspi.Text.get_character_count(now.node))
    else:
        raise Stop(3, f'{c.role} {c.name!r} is not a field')
    got, until = None, time.monotonic() + 1
    while time.monotonic() < until:
        c.node.clear_cache_single()
        now = control(c.node, c.app, c.pid)
        got = read(now) if now else None
        if got == value:
            print(f'{c.name or c.role} = {value!r}')
            return
        time.sleep(.03)
    raise Stop(1, f'{c.role} {c.name!r} holds {got!r}, not {value!r}')


def use():
    if args.command == '_report':
        return report()
    found, cut = controls()
    if args.command == 'controls':
        if args.what:
            raise Stop(2, 'controls takes only options: --find TEXT --app NAME --all')
        return show(found, cut)
    if args.command == 'press':
        if len(args.what) != 1:
            raise Stop(2, 'press takes one NAME or number')
        press(pick(args.what[0], found))
        return report_after(found)
    pairs = [w.partition('=') for w in args.what]
    if not pairs or not all(name and eq for name, eq, _ in pairs):
        raise Stop(2, 'fill takes NAME=VALUE …')
    for target, value in [(pick(name, found), value) for name, _, value in pairs]:  # all found before any is changed
        fill(target, value)


if args.command in ('controls', 'press', 'fill', '_report'):
    try:
        use()
    except Stop as e:
        print(e)
        sys.exit(e.code)
    sys.exit(0)

items = []

def walk(node, path, depth):
    if len(items) >= 300:
        return
    item = {'path': path, 'name': node.get_name(), 'role': node.get_role_name()}
    try:
        states = node.get_state_set()
        item['focused'] = states.contains(Atspi.StateType.FOCUSED)
        item['active'] = states.contains(Atspi.StateType.ACTIVE)
        component = node.get_component_iface()
        if component:
            rect = component.get_extents(Atspi.CoordType.SCREEN)
            if rect.x > -100000 and rect.y > -100000:
                item['screen_bounds'] = [rect.x, rect.y, rect.width, rect.height]
            rect = component.get_extents(Atspi.CoordType.WINDOW)
            item['window_bounds'] = [rect.x, rect.y, rect.width, rect.height]
        text = node.get_text_iface()
        if text:
            item['text'] = text.get_text(0, min(text.get_character_count(), 300))
    except Exception as error:
        item['unavailable'] = str(error)
    items.append(item)
    if depth > 0:
        for index in range(min(node.get_child_count(), 100)):
            child = node.get_child_at_index(index)
            if child:
                walk(child, f'{path}/{index}', depth - 1)

root = Atspi.get_desktop(0)
for index in range(root.get_child_count()):
    app = root.get_child_at_index(index)
    if app:
        walk(app, str(index), min(max(args.depth, 0), 8) if args.command == 'tree' else 0)
print(json.dumps({'bus': os.environ['AT_SPI_BUS_ADDRESS'], 'nodes': items}, ensure_ascii=False))
