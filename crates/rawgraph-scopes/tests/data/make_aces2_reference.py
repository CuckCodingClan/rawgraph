"""ACES 2.0 SDR (sRGB, 100 nits, Rec.709) reference values from OpenColorIO's built-in ACES config.

Writes `aces2_reference.txt` lines `r g b -> R G B` (ACEScg linear in, sRGB-encoded display out),
plus the inverse direction for display codes. Used to check RawGraph's port.
"""
import itertools
import sys

import PyOpenColorIO as ocio

cfg = ocio.Config.CreateFromBuiltinConfig("studio-config-latest")
displays = list(cfg.getDisplays())
display = next(d for d in displays if d.startswith("sRGB"))
views = list(cfg.getViews(display))
view = next(v for v in views if "ACES 2.0" in v and "100" in v and "709" in v)
print("config", cfg.getName(), "display", display, "view", view, file=sys.stderr)

fwd = cfg.getProcessor(ocio.DisplayViewTransform(src="ACEScg", display=display, view=view)).getDefaultCPUProcessor()
inv = cfg.getProcessor(
    ocio.DisplayViewTransform(src="ACEScg", display=display, view=view, direction=ocio.TRANSFORM_DIR_INVERSE)
).getDefaultCPUProcessor()

scene = [
    (0.0, 0.0, 0.0), (0.18, 0.18, 0.18), (1.0, 1.0, 1.0), (0.01, 0.01, 0.01), (4.0, 4.0, 4.0), (16.0, 16.0, 16.0),
    (0.5, 0.1, 0.05), (0.05, 0.4, 0.1), (0.05, 0.08, 0.6), (0.6, 0.5, 0.05), (0.1, 0.5, 0.6), (0.5, 0.05, 0.5),
    (2.0, 0.2, 0.1), (0.2, 1.5, 0.3), (0.1, 0.2, 3.0), (0.3, 0.25, 0.2), (0.9, 0.7, 0.6), (0.02, 0.03, 0.05),
]
for v in (0.0, 0.25, 0.5, 1.0, 2.0):
    for c in itertools.product((0.0, v), repeat=3):
        if c not in scene:
            scene.append(c)

display_codes = [
    (1.0, 1.0, 1.0), (0.0, 0.0, 0.0), (0.5, 0.5, 0.5), (0.75, 0.75, 0.0), (0.0, 0.75, 0.75), (0.0, 0.75, 0.0),
    (0.75, 0.0, 0.75), (0.75, 0.0, 0.0), (0.0, 0.0, 0.75), (0.75, 0.75, 0.75), (0.2, 0.4, 0.6), (0.9, 0.3, 0.1),
]

with open(sys.argv[1] if len(sys.argv) > 1 else "aces2_reference.txt", "w") as f:
    f.write(f"# OpenColorIO {ocio.__version__} {cfg.getName()} / {display} / {view}\n")
    for s in scene:
        d = fwd.applyRGB(list(s))
        f.write("F %.9g %.9g %.9g %.9g %.9g %.9g\n" % (*s, *d))
    for d in display_codes:
        s = inv.applyRGB(list(d))
        f.write("I %.9g %.9g %.9g %.9g %.9g %.9g\n" % (*d, *s))
