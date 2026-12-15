# UI icons

Static UI icons are plain SVG files in this folder. The Slint frontend (`crates/rawgraph-slint`)
references them with `@image-url(...)`, so the Slint compiler embeds them into the binary at build
time; the app never reads this folder at runtime.

## Edit an icon

1. Edit the `.svg` file. Keep `viewBox="0 0 24 24"`; one unit is one point on screen.
2. Keep `stroke="currentColor"` (or `fill="currentColor"`) for anything that should follow the
   theme. `RgIcon` (in `crates/rawgraph-slint/ui/widgets.slint`) draws the icon with Slint's
   `colorize`, which replaces the colour with its `tint` (normal / hover / selected / disabled).
3. Rebuild `rawgraph-slint`.

Because `colorize` paints every visible pixel in the tint, fixed colours and gradients inside an SVG
do not survive in a tinted icon; use them only in an icon that is shown without `RgIcon` / `colorize`.

## Add an icon

1. Add `my-icon.svg` here.
2. Add one line to the `Icons` global at the top of `crates/rawgraph-slint/ui/widgets.slint`:
   `out property <image> my-icon: @image-url("../../../assets/icons/my-icon.svg");`
3. Use it: `RgIcon { source: Icons.my-icon; tint: Theme.text; }` or
   `IconButton { icon: Icons.my-icon; clicked => { ... } }`.

A few one-off icons are referenced directly with `@image-url` in the `.slint` file that uses them
(for example `controls.slint`); prefer the `Icons` global for anything used in more than one place.

## Not in this folder

Procedural pictures stay in code: choice swatches and live colour swatches (tint swatches of the
Lift / Gamma / Gain headings, gradient bars). They depend on parameter values.

## Notes

- The pin/unpin pair is two files; `unpin.svg` is `pin.svg` plus a slash.
- `wb-*.svg` (as-shot, daylight, cloudy, shade, tungsten, fluorescent, flash, custom) are the modes of the
  White Balance icon row in the Controls.
- `eyedropper.svg` is the White Balance **Pick** button (Pick neutral).
- `orient-0/90/180/270.svg` are the Orientation buttons of the Crop / Rotate card (a frame with an
  arrow pointing where the top of the picture goes); `flip-horizontal.svg` / `flip-vertical.svg` its flip
  toggles, `auto-level.svg` **Auto**, `level.svg` the **Level** line tool (a ruler) and `aspect-swap.svg`
  the portrait / landscape switch of the Aspect row.
