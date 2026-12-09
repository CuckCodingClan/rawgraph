# App icon

- `rawgraph.svg` is the source of the RawGraph app icon (512 × 512, fixed colours). It is not a UI
  glyph: it does not belong in `assets/icons/` and is never tinted.
- `rawgraph.ico` is derived from the SVG and holds 16, 32, 48 and 256 px images (PNG-compressed).

Where they are used:

- The SVG is the main window's icon (`icon:` of `MainWindow` in `crates/rawgraph-slint/ui/main.slint`),
  embedded at build time. It shows in the taskbar, Alt+Tab and on Linux window managers.
- The ICO is linked into `rawgraph-slint.exe` as a Windows resource by `crates/rawgraph-slint/build.rs`
  (`embed-resource`), so Explorer, shortcuts and pinned taskbar entries show it before the app runs.

## Update the icon

1. Edit `rawgraph.svg`.
2. Regenerate `rawgraph.ico` from it with all four sizes, for example with ImageMagick:

   ```
   magick -background none rawgraph.svg -define icon:auto-resize=256,48,32,16 rawgraph.ico
   ```

   Check the 16 and 32 px images by eye; small sizes may need a simplified drawing.
3. Commit both files together and rebuild. Windows caches file icons: if Explorer still shows the old
   one, rename the exe or clear the icon cache.
