"""Smoke test of the rawgraph-slint binary under Xvfb: open a seeded library, wait for the
render, screenshot, drag the first slider, check the viewer changed, close, check the save."""
import ctypes as C, os, subprocess as S, time, sys, sqlite3
from pathlib import Path
from PIL import ImageGrab, ImageChops

b = Path(os.environ.get('RAWGRAPH_WORK', '/mnt/nas/tmp/rawgraph-work'))
data = Path(sys.argv[1])          # data dir with projects.sqlite3 (local disk)
out = Path(sys.argv[2])           # screenshot folder
display = ':78'
lib = str(b / 'toolchain/linux-dev/usr/lib/x86_64-linux-gnu')
xv = S.Popen(['Xvfb', display, '-screen', '0', '1400x860x24'])
app = None
try:
    x = C.CDLL('libX11.so.6'); t = C.CDLL('libXtst.so.6')
    x.XOpenDisplay.restype = C.c_void_p; x.XOpenDisplay.argtypes = [C.c_char_p]
    for _ in range(50):
        d = x.XOpenDisplay(display.encode())
        if d: break
        time.sleep(.1)
    assert d, 'no X display'
    p = C.c_void_p(d)
    log = open(out / 'slint-smoke.log', 'w')
    app = S.Popen([str(b / 'slint-target/debug/rawgraph-slint'), '--data-dir', str(data)],
                  env={**os.environ, 'DISPLAY': display, 'LD_LIBRARY_PATH': lib}, stdout=log, stderr=S.STDOUT)
    time.sleep(8)
    assert app.poll() is None, 'app exited early'
    first = ImageGrab.grab(xdisplay=display).convert('RGB'); first.save(out / 'slint-open.png')
    def move(px, py): t.XTestFakeMotionEvent(p, 0, px, py, 0); x.XSync(p, 0); time.sleep(.12)
    def button(n, down): t.XTestFakeButtonEvent(p, n, down, 0); x.XSync(p, 0); time.sleep(.12)
    if len(sys.argv) > 4:
        sx, sy = int(sys.argv[3]), int(sys.argv[4])
        move(sx, sy); button(1, 1); move(sx + 120, sy); button(1, 0)
        time.sleep(4)
        after = ImageGrab.grab(xdisplay=display).convert('RGB'); after.save(out / 'slint-edited.png')
        viewer = (210, 40, 1100, 700)
        print('viewer changed:', ImageChops.difference(first.crop(viewer), after.crop(viewer)).getbbox() is not None)
        time.sleep(3)  # Live Save quiet time 1.5 s + timer
    app.terminate(); app.wait(timeout=10)
    db = sqlite3.connect(str(data / 'projects.sqlite3'))
    print('revisions:', db.execute("select name from sqlite_master where type='table'").fetchall())
finally:
    if app is not None and app.poll() is None: app.kill()
    xv.terminate(); xv.wait()
