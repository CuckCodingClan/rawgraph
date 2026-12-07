# UI icons

Static UI icons are plain SVG files in this folder. They are embedded into the binary at build
time (`include_str!` in `crates/rawgraph-icons`), so the app never reads this folder at runtime.

## Edit an icon

1. Edit the `.svg` file. Keep `viewBox="0 0 24 24"`; one unit is one point on screen.
2. Keep `stroke="currentColor"` (or `fill="currentColor"`) for anything that should follow the
   theme. The app renders `currentColor` white and tints it for normal / hover / selected / disabled.
3. Rebuild. `cargo test -p rawgraph-icons` checks that every icon parses and renders.

Fixed colours and `linearGradient` / `radialGradient` fills work (resvg), but they are multiplied by
the tint, so use them only for icons that are meant to be drawn with a white tint.

## Add an icon

1. Add `my-icon.svg` here.
2. Add one line to the `icons!` list in `crates/rawgraph-icons/src/lib.rs`: `MyIcon => "my-icon"`.
3. Use it: `icons::button(ui, Icon::MyIcon, "Accessible name", enabled)` in `rawgraph-app`, or
   `rawgraph_icons::paint(painter, Icon::MyIcon, centre, tint)` anywhere.

A test fails if an SVG here is not registered, or a registered one is missing or does not render.

## Not in this folder

Procedural pictures stay in code: the Generator/Filter choice swatches (`swatch_for`, `swatch_row`
in `crates/rawgraph-app/src/icons.rs`) and live colour swatches. They depend on parameter values.

## Notes

- The pin/unpin pair is two files; `unpin.svg` is `pin.svg` plus a slash.
- `wb-*.svg` (as-shot, daylight, cloudy, shade, tungsten, fluorescent, flash, custom) are the modes of the
  White Balance icon row in the Slint Controls.
- Icons are rasterised once per size and cached as textures (24 px at 1x, 48 px at 2x, ...).
