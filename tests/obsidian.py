#!/usr/bin/env python3
"""The private Obsidian on a vault made for the test, with a plugin made for it too.

    python3 tests/obsidian.py

The real vault is never named here: AGENT_DESK_VAULT is set before the session starts.
"""
import json
import os
import subprocess
import time

from harness import A, B, DESK, ENV, check, desk, main, raw, until


def plugin(at, version):
    at.mkdir(exist_ok=True)
    (at / 'manifest.json').write_text(json.dumps({'id': 'probe', 'name': 'Probe', 'version': version, 'minAppVersion': '1.0.0', 'author': 'test', 'description': 'test'}))
    (at / 'main.js').write_text(f"module.exports = class extends require('obsidian').Plugin {{ onload() {{ window.probe = '{version}'; }} }};")
    return at


def tree(at):
    return {str(p.relative_to(at)): (p.read_bytes(), p.stat().st_mtime_ns) for p in at.rglob('*') if p.is_file()}


def part_obsidian(tmp, reach):
    vault = tmp / 'vault'
    (vault / '.obsidian').mkdir(parents=True)
    (vault / 'sub').mkdir()
    (vault / '.obsidian/app.json').write_text('{"promptDelete":false}')
    (vault / 'One.md').write_text('# One')
    (vault / 'sub/Zwei ünï.md').write_text('[[One]]')
    real = tree(vault / '.obsidian')
    s = '-s', A
    desk(*s, 'start', '--width', 1000, '--height', 700, AGENT_DESK_VAULT=str(vault))
    build = plugin(tmp / 'plugin', '1.0.0')

    began = time.monotonic()
    p = subprocess.Popen([DESK, *s, 'obsidian', '--plugin-dir', build, '--wait-window', 'vault'], stdout=subprocess.PIPE, text=True, env=ENV)
    until('it is being prepared', lambda: 'obsidian' in desk(*s, 'ps'))
    at = time.monotonic()
    refused = raw(A, 'obsidian')
    check('a second launch meanwhile is refused, at once', 'being prepared' in refused.get('error', '') and time.monotonic() - at < 1)
    check('and the first was still at it', p.poll() is None)
    pid, window = p.communicate(timeout=60)[0].split()
    print(f'   ready after {time.monotonic() - began:.1f} s')
    check('the window is the vault, not the scratch one', any(w['id'] == int(window) for w in json.loads(desk(*s, 'windows', '--json'))['windows']))
    check('its commands are waited for', desk(*s, 'obsidian-cli', 'files').split('\n')[:2] == ['One.md', 'sub/Zwei ünï.md'])

    def js(code):
        return desk(*s, 'obsidian-cli', 'eval', f'code={code}').strip().removeprefix('=> ')
    check('it has a config folder of its own', js('app.vault.configDir') == f'.obsidian-agent-{A}' and js('app.vault.adapter.basePath') == str(vault))
    check('with the real settings', js("app.vault.getConfig('promptDelete')") == 'false')
    check('the plugin runs', js('window.probe') == '1.0.0')
    plugin(build, '1.0.1')
    check('and is replaced without a restart', '1.0.1' in desk(*s, 'obsidian-reload') and js('window.probe') == '1.0.1')
    check('a file is shown in the explorer', len(desk(*s, 'obsidian-reveal', 'sub/Zwei ünï.md').split()) == 2)
    check('a missing one is an error', 'not a file' in desk(*s, 'obsidian-reveal', 'none.md', ok=False))
    check('launching again uses the one that runs', desk(*s, 'obsidian', '--wait-window', 'vault').split()[1] == window)
    # A plugin that takes its time holds up nobody else.
    slow = subprocess.Popen([DESK, *s, 'obsidian-cli', 'eval', 'code=new Promise(r => setTimeout(() => r("late"), 3000))'], stdout=subprocess.PIPE, text=True, env=ENV)
    time.sleep(.3)
    at = time.monotonic()
    desk(*s, 'pause')
    desk(*s, 'resume')
    check('a pause gets through while Obsidian works', time.monotonic() - at < 1 and slow.poll() is None)
    check('and the answer still comes', 'late' in slow.communicate(timeout=20)[0])
    check('another vault can not be asked for', 'one vault' in desk(*s, 'obsidian-cli', 'vault=x', 'files', ok=False))
    js("app.vault.setConfig('promptDelete', true); await app.vault.saveConfig?.()")
    desk(*s, 'kill', pid)
    check('the real settings were never written', tree(vault / '.obsidian') == real)

    # An Obsidian that can't start says why, with and without a window to wait for.
    desk(*s, 'stop')
    bad = tmp / 'bin'
    bad.mkdir()
    (bad / 'obsidian').write_text('#!/bin/sh\n[ "$1" = wait ] && exec sleep 60\necho "broken build, asked for $*" >&2\nexit 3\n')
    (bad / 'obsidian').chmod(0o755)
    desk(*s, 'start', AGENT_DESK_VAULT=str(vault), PATH=f'{bad}:{os.environ["PATH"]}')
    for more in ((), ('--wait-window', 'vault')):
        check('a broken Obsidian shows its log', 'broken build' in desk(*s, 'obsidian', *more, ok=False))
    # Another Obsidian that runs already is no reason to open the vault unprepared.
    desk(*s, 'run', '--', bad / 'obsidian', 'wait', f'--user-data-dir={tmp}/other')
    check('an Obsidian from run is not the private one', f' {vault}\n' not in desk(*s, 'obsidian', ok=False))


def part_above(tmp, reach):
    """The vault holds agent-desk's own state, the scratch vault with it."""
    vault = tmp / 'above'
    (vault / '.obsidian').mkdir(parents=True)
    (vault / '.obsidian/app.json').write_text('{}')
    real = tree(vault / '.obsidian')
    s = '-s', B
    desk(*s, 'start', '--width', 1000, '--height', 700, AGENT_DESK_VAULT=str(vault), XDG_STATE_HOME=str(vault / 'state'))
    pid = desk(*s, 'obsidian', '--wait-window', 'above', XDG_STATE_HOME=str(vault / 'state')).split()[0]
    said = desk(*s, 'obsidian-cli', 'eval', 'code=app.vault.configDir + " in " + app.vault.adapter.basePath')
    check('a vault above the scratch one is opened with its own settings too', f'.obsidian-agent-{B} in {vault}' in said)
    desk(*s, 'kill', pid)
    check('and never without', tree(vault / '.obsidian') == real)


if __name__ == '__main__':
    main({'obsidian': part_obsidian, 'above': part_above})
