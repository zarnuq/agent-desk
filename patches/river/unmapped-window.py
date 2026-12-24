"""Open a window and close it before it was ever drawn, over the raw Wayland protocol.

This ends a river 0.5.2 without the patch beside it, with everything in it. Try it on an agent
desktop: agent-desk run -- python3 unmapped-window.py; agent-desk logs
"""
import os, socket, struct, sys, time
s = socket.socket(socket.AF_UNIX); s.connect(os.path.join(os.environ['XDG_RUNTIME_DIR'], os.environ['WAYLAND_DISPLAY']))
def send(obj, op, *args):
    b = b''
    for a in args:
        if isinstance(a, str):
            d = a.encode() + b'\0'; b += struct.pack('I', len(d)) + d + b'\0' * (-len(d) % 4)
        else: b += struct.pack('I', a)
    s.sendall(struct.pack('II', obj, (8 + len(b)) << 16 | op) + b)
buf = b''
def events(seconds):
    global buf
    end = time.time() + seconds
    while (left := end - time.time()) > 0:
        s.settimeout(left)
        try: data = s.recv(65536)
        except TimeoutError: break
        if not data: sys.exit('the compositor is gone')
        buf += data
        while len(buf) >= 8:
            obj, x = struct.unpack_from('II', buf); n = x >> 16
            if len(buf) < n: break
            yield obj, x & 0xffff, buf[8:n]; buf = buf[n:]
send(1, 1, 2)                       # get_registry -> 2
names = {}
for obj, op, body in events(.2):
    if obj == 2 and op == 0:
        name, n = struct.unpack_from('II', body); names[body[8:8 + n - 1].decode()] = name
send(2, 0, names['wl_compositor'], 'wl_compositor', 4, 3)
send(2, 0, names['xdg_wm_base'], 'xdg_wm_base', 1, 4)
send(3, 0, 5)                       # surface 5
send(4, 2, 6, 5)                    # xdg_surface 6
send(6, 1, 7)                       # toplevel 7
send(7, 3, 'never drawn')           # set_app_id
send(5, 6)                          # commit
got = False
for obj, op, body in events(.5):
    if obj == 6 and op == 0: got = True; send(6, 4, *struct.unpack('I', body))
print('configured' if got else 'no configure')
send(7, 0); send(6, 0); send(5, 0)  # destroy toplevel, xdg_surface, surface
for _ in events(1): pass
print('still there')
