# User guide

[Back to RawGraph](../README.md) · [Node reference](node_structure.md)

## Windows startup and console

RawGraph opens with a small start window (logo, build and the current step such as "Starting GPU" or "Opening library") that closes when the editor appears; screenshot, benchmark and dump runs skip it.

The Windows GUI starts without creating a console. With command-line arguments, RawGraph attempts to attach to the parent console for help, errors and other output; GUI-subsystem programs may return the shell prompt before their output appears. A launch without a parent console does not create one. Debug builds (`cargo run` without `--release`) keep their console for development.

RawGraph opens maximized the first time and then the way you left it (maximized or at its size and place, on the same display); if that display or place is gone it opens maximized or centred on the primary display. Full screen (F11) is not restored: the window comes back maximized.

## Graph workspace

Click a node to preview its result. Pin the viewer (pin button bottom left in the viewer, "Following selection" / "Pinned") to keep that node and photo visible while you select and edit another node; click it again to unpin. The same bar has **Display exposure** (−6 to +6 EV): it brightens or darkens only the viewer picture and the scopes, never exports or thumbnails; drag along it, double-click to reset to 0 EV. A pill bottom right says **Preview** while the fast low-resolution stage is shown and **Rendering…** while the full picture is being made; a render error, or a photo that is not part of the viewed node's collection, is shown as a notice in the middle of the viewer. With no selected or pinned node, there is no preview. New graphs no longer include an Output node; old graphs can still be opened. Use an Export node to save files or Quick Export to write from the stage you are viewing.

The gallery, scopes, and Clean Feed follow the single viewer or the right **Primary** pane in Split Viewer, not the selected node of the Controls panel. The gallery lists the primary node’s collection and highlights the primary image. Each node’s gallery remembers the photo last selected in it, so switching to another node or collection and back returns to that photo instead of the first one (for the current session). Compare (key C: split, side by side, off; View > Set as reference) shows a **Reference** pane next to the **Current** one. Both panes have independent **Pin image** and **Pin node** buttons; an unpinned dimension follows the selection, and Set as reference pins the reference image. The reference is rendered live, so it follows edits, the display exposure and the view tone (it is made at preview size). The Current pane's pins are the viewer pin. The left **Reference** pane does not drive the gallery, scopes, or Clean Feed. Wheel and arrow navigation and gallery clicks stay in the primary collection; unpin the primary image to step through it. In both single and Split View, click toggles between Fit and 2× or 3× Fit. Ctrl+scroll zooms continuously around the pointer; Ctrl+0 returns to Fit. Plain scroll or swipe navigates between images. In Single View, zooming past the preview’s detail asks for a sharper render, up to source resolution where texture limits allow. The preview stays visible while detail renders. Split View still magnifies its rendered previews. Drag a connection from a port to blank canvas to add and wire a compatible node. You can delete any node, including the last Source, and undo the deletion. An empty graph has a blank viewer and an empty gallery. A new project starts with Source → Develop → Export; the Export node asks for an output folder until one is set.

## Metadata panel

When Gallery is open, drag the Metadata panel's lower edge to resize it; the size stays put while moving between photos. Metadata uses the full column width and long values wrap.

The **Metadata** panel (top of the left column, above the Gallery) inspects the Primary photo without changing it or decoding its pixels. Search matches section, name, or value; Copy copies matching rows. Click a value (in the summary or in **All fields**) to copy that whole value; "Copied" appears next to it for a moment. Selecting part of a value is not possible. Capture, camera, lens, file, GPS and description summaries precede the collapsible raw lists. The panel reads available EXIF from supported containers, embedded XMP in JPEG, PNG and TIFF, both `.xmp` sidecar naming conventions, and traditional IPTC in JPEG Photoshop APP13 resources. When EXIF cannot be read, supported RAW metadata is used as a fallback. Data differs between files; missing fields are not proof they were absent from an unsupported container.

MakerNotes and other undefined binary blobs are reported as present but not decoded. Extended JPEG XMP, embedded XMP in CR3/ISO-BMFF and IPTC outside JPEG APP13 are not decoded. Sidecars are limited to 4 MiB, the panel to 4096 fields and each value to 2048 characters. Reload refreshes the current result.

## Gallery thumbnails

The gallery keeps filenames, ratings and flag badges visible. Capture details such as ISO, shutter and aperture are in the **Metadata** panel. In the gallery filter row, the arrow changes sort direction and the circular arrow clears filters without changing the sort; hover either icon for its action. **Filter by name** keeps the images whose file name contains the typed text (any case). **ISO min** / **ISO max** keep the images whose ISO lies in that range (bounds included); an image without a recorded ISO is hidden while a bound is set, and a field that is empty or not a number sets no bound. Clear filters empties these fields too. The gallery can also sort by the [content values](#content-metadata) (brightness, sharpness and so on) and show similar pictures.

Each tile uses the Primary viewer's stage and display settings, but renders its
own photo even when the Primary viewer pins a different photo. Group edits update
all affected photos; Individual edits only update the affected photos (the photo on screen, or every photo selected in the gallery). Camera JPEGs
are provisional until the editable render is ready. Thumbnails and provisional
previews honour an embedded input colour profile (Adobe RGB, Display P3 and other
matrix/TRC RGB profiles, in JPEG, PNG and TIFF files and in the JPEG previews of RAW
files): they are converted to sRGB the same way as the full decode, after the shrink,
so the cost is small (about 0.2 ms per 256 px thumbnail). Camera previews rarely carry
a profile: a RAW preview is converted only when its own JPEG (found through the file's
TIFF structure, header read only, at most 256 KB) contains a complete ICC profile and the
JPEG has the size of the preview that was decoded. An EXIF or Interop colour-space tag
without a profile is not interpreted, and RAW containers that are not TIFF-based (CR3, RAF
and others) are shown as sRGB. Profiles that cannot be used are ignored, as in the full
decode. Thumbnails stored in the disk cache before this change are not read any more
(the cache key carries a colour version) and are regenerated. The tile retains its last picture while rendering. Depth Map, Pixel Sort and stages measured as slow defer
updates during a drag; a small amber dot means the picture is stale.

**View → Settings → Editable thumbnail cache** sets the disk budget of the edited
gallery tiles (default **8 GiB**, least recently used removed first; stored in
`cache/thumbs/edited` next to the library). Set it to 0 to keep them in memory
only: the stored tiles are removed and edited tiles are rendered again after every
start. This cache is separate from the camera-preview thumbnail cache (**Thumbnail
cache on disk**). Reduced-resolution effects can look different from a full
viewer proxy or export.

**View → Settings → Preview size** (1280, 1920, 2560 or 3840 px on the long edge,
default 2560) is the size of the picture the viewer and the neighbour
prefetch work on (the scopes use it only while a slider is dragged; at rest they analyse the full resolution). A change takes effect at once: the decoded pictures are dropped,
the shown image is rendered again and the neighbours are decoded again at the new
size. Zooming in past the preview still loads more detail.

## Stats

The **Stats** panel (title bar button and View menu, formerly *Timeline*) sits under the viewer and has two views, switched on and off with the **Timeline** and **Scatter** buttons in its header. At least one is always on; with both on they sit side by side, half the width each. Which views are on and every option below are remembered.

### Timeline view

The images over their **capture time** (X is always the time). Controls, left to right:

- **Breakdown** colours the bars by a property (camera, lens, ISO, rating, folder, keyword …).
- **Stacked / Lanes**: one stacked bar per bin, or one lane per breakdown key on a shared scale.
- **Bin** *Auto* picks the finest step whose bars are still at least 3 px wide at the current zoom and panel width (shown in the picker, e.g. *Auto (5 min)*), and recomputes it on every zoom, pan and resize. The steps go 1, 2, 5, 10, 15, 30 s, 1, 2, 5, 10, 15, 30 min, 1, 2, 3, 6, 12 h, 1, 2 d, 1, 2 weeks, 1, 3, 6 months, 1 year. With gap compression on, the hidden gaps do not count, so a few shoots months apart still get fine bars.
- **Gap compression** (switch plus threshold box) shrinks every stretch without photos that is longer than the threshold to a hatched band that shows the time it hides. Type the threshold (`30s`, `5m`, `1h30m`, `2d`) or drag / scroll on the box.

The strip under the axis is the overview of the whole collection: drag the window or its edges to zoom and pan. The mouse wheel zooms, the middle button pans, a double-click fits. A drag in the plot selects a time range and filters the gallery to it; in **Lanes** it selects a box, a time range across a range of lanes, and a click selects one bin in one lane.

### Scatter view

One property against another. Controls: **X**, **Y** and **Colour** (the breakdown).

- **X** and **Y** are grouped into *Capture* and *Content*; the content axes (brightness, saturation, hue, contrast, warmth, sharpness, noise, colourfulness, sky share, persons) are described under [Content metadata](#content-metadata). **EV** is the exposure value EV100 from aperture, shutter time and ISO (the same number as *EV100* in the Metadata panel and the Metadata Filter); images without one of the three count as missing. ISO, aperture and shutter speed use a log scale.
- With an axis as **Y** each bubble is a group of images that share an X cell, a Y cell and a colour key: its area grows with the number of images. The cells are a few pixels fine and get coarser until there are at most 2000 bubbles. Y is never the same axis as X: picking X's axis for Y swaps the two (the first default is ISO against shutter speed, or time against ISO).
- **Y = Images** draws a histogram of X instead: the number of images per X bin, stacked by the colour key. The bins are automatic (the finest nice step with bars at least 6 px wide).

Both axes use the same tick rule (whole stops for ISO, shutter and aperture; at most six labels, fewer on a short axis), and the Y labels sit centred on their grid lines, so a bubble's height reads directly against them. The Y axis always covers every image with both values, out to the next tick beyond the data. Hover a bubble for its count, its X and Y values and its key; click it to filter the gallery to its images, or drag a box to filter to every image inside (legend keys switched off are left out). On the histogram a drag selects an X range. Images without the X or the Y value are counted in the note below the chart. The wheel, the middle button and a double-click zoom, pan and fit along X; Y always spans all images.

### Range filter

A drag in either view filters the gallery (one filter at a time; a new drag replaces it). The chip in the header names the view, the number of images and the ranges in the axis' own values: *Scatter: 12 images · X: ISO 200 – 400 · Y: 1/250 – 1/60* (ISO, shutter times and f-numbers rounded to the camera's third stops, EV to one decimal). Its **X** or Esc clears the filter.

**Metadata Filter mode.** While a Metadata Filter node is selected, the view that can show the filter's key shows what enters that filter over the key, with every range of the node drawn as a coloured band (see [Editing ranges in the Stats panel](#editing-ranges-in-the-stats-panel)): the capture time in the Timeline view, every other key in the Scatter view as a histogram (X = the key, Y = Images). A view that is off is shown for as long as the node is selected. A chip *Metadata Filter: ISO* in the header says so; its **X** returns to your normal views for this node. Your own axes, breakdowns, bins and zoom are not changed and are back as soon as another node is selected.

## Metadata Filter node

Add Node -> Collection -> **Metadata Filter** sorts the images that reach it by one piece of metadata. It replaces the old *Metadata Filter* and *Split by Metadata* nodes (older projects are converted when they open: a filter becomes a filter with one range, with the same result, see the node reference for the one case that differs).

1. Pick the **Key** in Controls: camera, lens, focal length (real and 35 mm equivalent), ISO, shutter time, aperture, exposure compensation, EV100, flash, exposure program / mode, metering mode, capture date / time, time of day, rating, pick / reject flag, colour label, keywords, file name, folder, RAW or rendered file, portrait / landscape / square, white balance mode, as-shot colour temperature, body and lens serial numbers, GPS position yes / no.
2. Add **ranges** (up to 12). What a range looks like depends on the key:
   - numbers: *Min* and *Max* (limits included);
   - text keys (camera, lens, file name, folder, serials, keywords): the text to look for, any part of the value, upper and lower case alike; **Text test** chooses *contains* or *does not contain*;
   - choice keys (flag, colour label, file type, orientation, exposure / metering / white balance mode, GPS): switch on the options the range takes;
   - capture date / time: *From* and *To* as `YYYY-MM-DD HH:MM` in the camera's local time; an empty field leaves that side open, and the end includes its last minute;
   - time of day: *From* and *To* as `HH:MM`; a range that starts after its end runs through midnight (22:00 to 02:00).
   A field that cannot be read turns red and the stored value stays.
3. Every range has its **own output** (named like the range, or *Range n*), and the **Unmatched** output carries everything that falls in no range. An image leaves through the first range that matches. **Missing metadata** decides what happens to images that do not have the value: *Unmatched* or *Exclude* (on no output).

For a plain filter use one range and connect its output; connect Unmatched to get the rest.

The key list also has the [content values](#content-metadata) (brightness, hue, sharpness, persons and others), including the hue ranges that wrap through 360 degrees.

### Editing ranges in the Stats panel

With the Stats panel open, selecting the node shows its input over the key (capture time in the Timeline view, other keys in the Scatter view as a histogram), each range as a band in its own colour with its name and image count; bars inside a range take its colour, Unmatched images are grey. The same colour marks the range's row in Controls. Both stay in step: typing a value in Controls moves the band, dragging a band updates the row while you drag.

- **Drag on empty plot space** to add a range from where you pressed to where you let go. The ends snap to useful values: the capture time to whole seconds (or whole bins), ISO, shutter time and aperture to the camera's third-stop values (or to a recorded value next to one), the other keys to the bin step.
- **Drag a band's left or right edge** to move that limit; **drag the band** to move the whole range (it keeps its width, measured in stops on the ISO, shutter and aperture axes, and in real time across collapsed gaps).
- **Click** a band, its legend key or the colour mark of its row in Controls to select that range (highlighted in both places); a **double-click** on a band only selects it.
- **Right-click** a band for **Rename** and **Delete range**.

Every drag and every menu action is one undo step, stored like a Controls edit (for all images, or for the current image in *Individual* mode). Capture time ranges are absolute times; with **Gap compression** on, the bands sit on the compressed axis and drags map through it. Hue ranges that run through 360 are drawn at both ends.

Choice keys (flag, colour label, file type, orientation, exposure / metering / white balance mode, GPS) show one bar per option, coloured by the range that holds it. Click a bar to add that option to the selected range (click again to take it out; an option is in one range at a time); with no range selected, a click makes a new range of that option.

Text keys (camera, lens, file name, folder, serials, keywords), time of day and the number keys the Stats panel has no axis for (flash, exposure compensation, rating, hue strength, clipping, faces, closed eyes, subject brightness) are edited in Controls only; the Stats panel then stays as it is and the chip says *(edited in the Controls)*.

## Content metadata

RawGraph measures a few values from the picture itself for every image: how bright, colourful, sharp or noisy it is, which colour dominates, and (with the AI models) how many people and how much sky it shows. They appear in the Metadata panel, can be sorted in the gallery, filtered with the Metadata Filter and plotted in the Stats panel.

**How they are measured.** The values come from a neutral, small decode of the file: as-shot white balance, the default tone and display transform, no node edits, long edge 1024 px. A RAW file is decoded from the RAW data, not from the camera's JPEG preview, so values of different cameras and of the same shot as RAW and JPEG are comparable; rendered files (JPEG, PNG, TIFF) are decoded the same way. Because no edits are applied, the values describe the photo as shot, not as you edited it (see *Measure on: Edited* below for that).

**When.** After a folder is imported, a background pass measures every image that has no values yet (or whose values come from an older version of the maths, which are recomputed once). It runs at low priority and you can keep working; the values appear as they are done, and images not measured yet count as *missing* in filters and the Stats panel.

**One read per file.** The folder scan reads only the file headers (capture date, camera, lens, exposure). The rest of the metadata, the white balance as shot, DNG baseline exposure, the camera roll / pitch from the maker notes and the developed size, comes from the same background pass, from the same file open as the small decode, so no file is read twice in the background. Images whose content values are already there but whose metadata is not (projects saved by older versions) get only the metadata read, once. If you open an image before the pass reaches it, the viewer's decode reads the white balance at the same time and stores it, and the pass puts the image you look at first.

**Progress.** The status bar shows one line for all of this background work, with a small bar like the folder scan's: "Analysing 1,200 / 3,500" (an image counts as done when it has its content values and its full metadata). While the folder scan is still running it says "Analysis waits for the folder scan: 1,200 / 3,500", and images the pass could not read are named ("(2 unreadable)"). The line disappears when every image is analysed. When the gallery is sorted by a content value, or the selected node is a Metadata Filter with a content key, a thin line under the gallery header says how many of the listed images already have that value, for example "Brightness: 1,200 / 3,500 measured", and disappears once all of them have it. For the AI values it also says when they cannot arrive: "Needs the AI models: use an AI Mask node once", or that the background AI analysis is switched off in Settings.

**The values.**

| Value | Range | Meaning |
| --- | --- | --- |
| Brightness | 0 to 100 | Mean lightness (CIE L*) of the picture. |
| Saturation | 0 to 100 | Mean colour saturation. |
| Hue | 0 to 360 degrees | The dominant colour (0 red, 60 yellow, 120 green, 180 cyan, 240 blue, 300 magenta), the circular mean weighted by saturation. |
| Hue strength | 0 to 100 | How clear that dominant colour is. Below 10 there is no dominant colour and Hue counts as missing. |
| Contrast | 0 to 100 | Spread of lightness: the 95th minus the 5th percentile of L*. |
| Highlights clipped / Shadows clipped | 0 to 100 % | Share of pixels at the white or black end. |
| Warmth | -100 to 100 | Negative is cool (blue), positive is warm (orange). |
| Sharpness | 0 to 100 | Focus and motion-blur score; higher is sharper. |
| Noise | 0 to 100 | Estimated noise level. |
| Colourfulness | 0 to 100 | Hasler-Suesstrunk colourfulness, scaled. |
| Palette | 3 colours | The three dominant colours, most frequent first. |

**AI values.** Persons, Faces, Sky (%) (the share of the picture that is sky) and Subject brightness need the AI models. They are only computed after the models are downloaded, which happens the first time you use an [AI Mask](#ai-mask); until then these values stay empty. Once the models are there the pass fills them in for all images in the background, the same way.

**Metadata panel.** The **Content** section shows the values of the Primary photo with the palette as three colour swatches. Click a value to copy it like any other row.

**Gallery sort.** The sort menu of the gallery has the content values; the arrow reverses the direction. Images without a value go last. The order is set when you pick the sort or change a filter and then stays put: values that the background analysis delivers later do not move any thumbnail. Instead a **Re-sort (12 new)** button appears next to the sort; click it to put the newly measured images in their place. The button stays until you click it, also after the analysis has finished, so the gallery never jumps by itself.

**Metadata Filter.** The content values are keys of the [Metadata Filter](#metadata-filter-node): Brightness, Saturation, Hue (deg), Hue strength, Contrast, Highlights clipped (%), Shadows clipped (%), Warmth, Sharpness, Noise, Colourfulness, Persons, Faces, Sky (%) and Subject brightness. They are number keys with *Min* and *Max*. Hue is a circle, so a range whose *Min* is larger than its *Max* runs through 360: `330` to `30` takes the reds, `60` to `180` the yellows through cyan. Images without the value (not measured yet, no AI values, or no dominant hue) follow the **Missing metadata** setting.

**Measure on: Edited.** A content key of the Metadata Filter has the option **Measure on**: *Source picture* (the values above, fast, stored) or *Edited (this node's input)*. The edited option renders the picture arriving at the filter and measures that, so a filter after your Develop node sees the brightness you actually made. This is slow, since every image has to be rendered, so the results are cached and appear progressively: images not measured yet are treated as missing until their value arrives, and the filter output updates as they come in.

**Stats panel.** The Scatter view's X and Y pickers have a *Content* group: Brightness, Saturation, Hue (0 to 360 degrees with a tick every 60), Contrast, Warmth (-100 to 100), Sharpness, Noise, Colourfulness, Sky % and Persons (whole numbers, one bin per count). Images without the value are counted as missing, as with the capture axes. Details: [Stats](#stats).

**Show similar and duplicates.** **Show similar** in the gallery's context menu lists the images that look like the selected one, nearest first, using a perceptual hash of the small decode; it finds the same shot after exposure or size changes. Near-duplicates and bursts (taken within 2 s, or looking nearly the same) form groups; the **Best of group** filter in the gallery keeps one image per group: the one with the fewest closed eyes, then the sharpest. The gallery shows no group numbers.

## Metadata Edit node

Export metadata (artist, copyright, description, the camera / exposure / date / GPS / software choices) moved from the Export node to the **Metadata** node (Input/Output). Put it between your edits and the Export. Its Controls card lists the selected photo’s EXIF, IPTC and XMP fields. Per field you can:

- **Exclude** it (untick the include box),
- **Edit** its value (the original stays visible; double-click the name to go back to it),
- **Add** a custom field, and **Strip all** to drop everything except the values you set.

Values may use `{Model}`, `{DateTimeOriginal}` or `{filename}`. In Individual mode the edits belong to the selected photo.

With a Metadata node, JPEG, PNG, WebP, TIFF and AVIF exports carry the source’s readable EXIF fields, including GPS, unless you exclude or edit them. Source layout and offset tags, thumbnails, and proprietary MakerNotes are not copied. The export writes its own pixel dimensions, orientation and colour space. If an edited EXIF value cannot be parsed, the export warns and leaves the original unchanged. If EXIF exceeds JPEG’s segment limit, exclude large fields or choose another format.

JPEG and TIFF carry the source’s IPTC datasets as well as XMP. PNG, WebP and AVIF carry IPTC in XMP, using standard properties where available. Embedded XMP takes precedence over a neighbouring `.xmp` sidecar. Unedited fields are retained; Camera Raw develop settings and XMP copies of source dimensions and orientation are dropped because they no longer describe the exported pixels. If an XMP packet exceeds JPEG’s single-segment limit, the export warns and drops the largest non-essential properties first.

HEIC still uses its existing limited EXIF writer. The Export node has no metadata settings of its own: whatever reaches it is written (without a Metadata node: camera, exposure, date, GPS, author, software, description and keywords). To leave something out, put a Metadata node in front of the Export and exclude it. Older projects are converted so their files do not change: an Export that left fields out (GPS was off by default) gets a Metadata node in front of it that excludes the same fields, and the load note names them. Exports that already had a Metadata node upstream are left as they are.

### Capture time and camera sync

The **Capture time** section at the top of the Metadata node's card corrects the time each photo was taken, for everything behind the node. Files are not changed. The corrected time orders and groups images downstream (Timelapse order, HDR Merge and Panorama "Capture time" grouping, sort by capture date in the gallery, the Stats panel), fills the `{date}`, `{time}` and `{datetime}` rename tokens, and is written to `DateTimeOriginal`, `DateTimeDigitized` and `DateTime` on export (a value you set yourself on one of these fields wins; sub-second and time-zone offset fields are left alone). In the Metadata panel the Capture time row reads like `2024-05-01 14:03:22 (camera 13:58:10, offset +5 min 12 s)`.

- **Offset** mode adds one offset to every image. Type it as `+0:05:12`, `-1 d 2:00:00` or `5 min 12 s`.
- **Fixed time** mode gives every image the same time, typed as `2024-05-01 14:03:22`.
- **Sync camera from the selected image** sets an offset per camera. A camera with a sync uses it instead of the general offset. Cameras are told apart by body serial number, or by make and model when the file has no serial.

Syncing cameras from a watch photo:

1. At the start of a shoot, photograph a watch (or a phone clock showing the real time) with every camera.
2. Add a Metadata node after your Source and select it.
3. Click the watch photo of the first camera in the gallery. The card names the camera and shows the time its clock recorded.
4. Type the time the watch shows in **Actual time** (`14:03:22` keeps the photo's date; a full `2024-05-01 14:03:22` also works) and press **Sync**. The offset is the actual time minus the camera's time.
5. Repeat for each camera. Syncing a camera again replaces its offset. Click a camera in the list to jump to its watch photo, or **Remove** to forget it.

Every change is one undo step. Syncs belong to the node and, in Individual mode, to the selected photo like the field edits do; use All mode for a whole shoot. Photos without a capture time stay untimed unless Fixed time is on.

## Export node preview

Viewing an Export node automatically shows the result of the node's codec, using the node's settings, on the render worker. It writes no files. The preview can use a reduced-resolution image, so compression artifacts may differ from a full-resolution export.

- **Encode and decode again:** JPEG, PNG and TIFF 8-bit, WebP (lossy shows compression artifacts; lossless shows only the 8-bit quantisation), and HEIC through the system decoder (see HEIC export).
- **Lossless, shown unchanged with a note:** PNG and TIFF 16-bit, TIFF 32-bit float (the quantisation is not visible), Raw values (shown as stored, without display transform) and EXR.
- **AVIF:** this build has no AVIF decoder, so the picture is shown before encoding, with the note "No preview for AVIF".
- **HEIC without an encoder:** the picture is shown before encoding, with the reason.
- **XMP** has no image output.

### Format, bit depth and size

**Format** has one entry per file format: JPEG, PNG, TIFF, EXR, AVIF, WebP, HEIC and Adobe XMP sidecar. **Bit depth** appears under it for the formats that have more than one; each format remembers its own choice:

| Format | Bit depth |
|---|---|
| PNG | 8-bit, 16-bit |
| TIFF | 8-bit, 16-bit, 32-bit float |
| AVIF | 8-bit, 10-bit |
| EXR | 16-bit half float, 32-bit float (default) |
| JPEG, WebP, HEIC | 8-bit only |

TIFF 32-bit float stores the display-referred values in the output colour space as floats, unclamped. AVIF 10-bit encodes the picture from 16-bit samples, so smooth gradients keep more steps than 8-bit (the 8-bit file is also stored as 10-bit AV1, but from 8-bit samples). 12-bit AVIF and 10-bit HEIC are not offered: the AVIF encoder writes at most 10 bits and the Windows HEIF encoder accepts 8-bit only.

**Allow enlarging** sits right under the size rows (it appears for every Size except Original).

## WebP export

Export nodes and Quick Export support 8-bit WebP with alpha. Choose lossless or lossy compression; quality affects only lossy encoding. Pixels use the chosen display transform and output colour space. EXIF metadata is supported. With **Embed colour profile** (default on) the ICC profile of the output colour space is stored in an `ICCP` chunk of the extended (`VP8X`) container, for lossless and lossy files, so Display P3, Adobe RGB and Rec. 2020 files are tagged. Without it the file is a plain untagged WebP, which readers treat as sRGB.

## HEIC export

Export nodes and Quick Export can write 8-bit HEIC (quality 1 to 100). RawGraph bundles no HEVC encoder (patents and licences); it uses the operating system's:

- **Windows:** Windows Imaging Component HEIF encoder. It works while the **HEVC Video Extensions** and the **HEIF Image Extensions** from the Microsoft Store are installed. The ICC profile of the output colour space is embedded and EXIF (camera, lens, exposure, date, artist, copyright, description, software) is written through WIC; GPS is not written. The encoder accepts 8-bit only here; 10-bit is not offered. The file also states its colour coding (BT.709 matrix, full range, primaries and transfer of the output space) in a `colr nclx` property and in the bitstream, because WIC does not and other decoders (ffmpeg, libheif defaults) would assume BT.601 and shift colours; a patch chart decoded by ffmpeg lies within 2 code values of the source. Pictures with a side below 16 px are refused. Sizes the Windows encoder rejects (a tile remainder of 2 to 10 px above 4096 px, for example 4104x3080) are encoded on a canvas padded to a multiple of 64 and cropped back through the tile grid size (or `clap`), so every reader reports the real size.
- **macOS, Linux:** not available (no ImageIO implementation could be built and checked yet).

The Export node and Quick Export check this when they open (a trial encode on a worker thread). A failed check is repeated automatically after 30 seconds and with **Check again**, so installing the extensions works without restarting RawGraph. Without an encoder the HEIC option is greyed out with the reason "HEIC needs the HEVC Video Extensions from the Microsoft Store (or use AVIF)", and a batch that is set to HEIC is refused with the same message before any file is touched. HEIC import is not supported.

## Data-map export

Switch on **Raw values (no colour conversion)** on an Export node set to PNG,
TIFF or EXR for RGB normal maps or other encoded data. The values reaching the
node are written directly at the chosen bit depth, without display transform,
colour-space conversion, ICC profile or metadata: 8-bit and 16-bit clamp to 0–1
and round, TIFF 32-bit float and EXR keep them as they are (EXR then carries no
ACEScg chromaticities). Alpha is discarded except in EXR. Use Original size:
resizing averages values and does not renormalize normals. This does not undo
transforms applied upstream. Without Raw values the formats stay colour-managed.
Projects that used the old "PNG 16-bit data map" format open as PNG, 16-bit,
Raw values.

## Adobe XMP sidecars

Select **Adobe XMP sidecar** on an Export node. This metadata-only export writes
`<RAW stem>.xmp` into the chosen output folder for proprietary RAW files in the
node collection. DNG and rendered images are not supported. Move the sidecar
beside its matching RAW for Adobe to discover it. The output folder must not be
a source-photo folder. Existing sidecars are always skipped, regardless of the
node collision setting; output names ignore the filename template. Nothing is
rendered and originals are not modified. Duplicate stems share a sidecar name;
the first wins and subsequent entries are skipped.

Only the project star rating and colour-label text are written. Reject maps to
Adobe rating -1 (so an accompanying star rating cannot also be represented);
pick is not exported. Colour names use English label text and may not match
custom Adobe label sets. Graph edits, including tone and colour adjustments, are
not exported: Adobe processing is not equivalent to RawGraph. Other export
settings (size, colour space, profile and metadata groups) do not apply. A run
with mixed per-image XMP and rendered formats reports rendered items as failed;
run those separately. Quick Export remains a rendered-image export.

## What runs on the GPU

The viewer splits the graph at the node it shows. Everything upstream of the **last node the
GPU cannot run** is evaluated on the CPU (the *base*, cached and uploaded once); the nodes behind
it form the *tail*, a chain of GPU nodes (`rawgraph-gpu`, `chain.rs`) that is re-run for every
slider move, followed by the display transform. The CPU functions stay the reference: every GPU
operation is tested against them and agrees within one code value after the display transform
(measured differences below). Any error, out-of-memory condition or unsupported node falls back to
the CPU for that frame; the status bar then says why.

| Node | On the GPU | Notes |
| --- | --- | --- |
| Exposure, White Balance, Saturation, Contrast, Highlights / Shadows, Color Wheels, Tone Curve, Curves (all channels), Hue / Saturation, Vignette, Black & White | pointwise tail, fused into **one pass** | without a connected control map |
| Develop (exposure, contrast, vibrance, saturation, Legacy tone, white/black, dynamic) | pointwise tail | the base part (white balance) is the cached CPU base |
| Develop **Lights / Shadows / White / Black** (non-Legacy local tone) | neighbourhood node | the 512 px guided-filter grid is estimated on the CPU from the base with the exposure gain applied, cached by an id (16 grids, kept across images and also estimated for the neighbours that are preloaded) and uploaded once; the per-pixel part runs on the GPU. Dragging Lights, Shadows, White, Black, Contrast or Saturation re-runs the GPU chain but not the CPU estimate; changing Exposure or the base re-estimates the grid |
| Filter: Gaussian and Box, low and high pass | neighbourhood node | separable passes; radii from 16 px on use the same box-downscaled approximation as the CPU |
| Sharpen | neighbourhood node | luminance Gaussian (true below 4 px, box blur above), Detail damping and Masking edge mask in one apply pass |
| Filter with a connected radius map, Filter Lens/Motion/Radial/Diamond/Median/Bilateral, Sharpen with an amount map | CPU base | |
| Clarity, Dehaze, Defringe, Noise Reduction, Layer, Lens Correction, Transform, Depth Map, Normal Map, AI Mask, Colour Range, Pixel Sort, Grain, Stabilize, anything with a connected control map | CPU base | everything behind such a node still runs on the GPU |

Measured on an RTX 3070 with the headless `slider_to_frame_cpu_against_gpu` test (1280 px
picture, median of nine slider moves, evaluator time for the CPU, plan + chain + display for the
GPU, no window). Run it with
`RG_BENCH_EDGE=1280 cargo test -p rawgraph-slint --release slider_to_frame -- --ignored --nocapture`
(`RG_BENCH_EDGE` is the long edge; without an adapter it prints "skipped"). The figures below
were measured with the egui app's copy of the test; the Slint port repeats the same steps. Dragging Lights re-runs the whole GPU chain every frame; only the
CPU estimate of the 512 px grid is skipped: Develop Lights CPU 23.7 ms, GPU 2.5 ms; Filter radius CPU 7.5 ms, GPU 4.9 ms;
Sharpen amount CPU 8.2 ms, GPU 3.0 ms. CPU and GPU pictures of a generated 2560 px test image
(egui-app measurement; reproduce with `cargo run -p rawgraph-io --release --example gentest -- test/in.png 2560`,
`rawgraph-slint --open-folder test --dump-frame cpu.png --renderer cpu`, the same with `--renderer gpu`, and
`cargo run -p rawgraph-io --release --example pngdiff -- cpu.png gpu.png`) differed by at
most one code value in under 0.07 % of the pixels.

Intermediate textures: the base is never written. Passes ping-pong between a few scratch
textures of the base's size that belong to the display class; a third one exists only while an
operation needs the original next to its blurred copy (high pass, Sharpen after another node), and
a low-resolution pair only while a blur radius of 16 px or more is in the chain. A frame that needs
fewer textures frees the rest, a failed frame frees all of them, and a display class that is not
being rendered (another preview size) gives its whole pool back after every frame of the active
class. An out-of-memory error while allocating one first frees this class's pool and the uploaded
grids and tries once more; only if that fails too, the usual rules apply (everything is released,
this image is shown on the CPU). The six neighbourhood shaders are compiled when the GPU session
starts, so the first drag of Lights, Filter or Sharpen does not stall on a shader compile.

Non-finite pixels: the CPU box blur keeps one running sum per row, so a NaN or infinite pixel
spreads along the rest of its row (and then column); the GPU sums each window separately, so the
damage stays within the blur radius. Finite pictures (all of them in practice) are not affected.

## Sharpen

The Sharpen node uses Lightroom's controls and defaults. A new node starts at **Amount 40, Radius 1.0, Detail 25, Masking 0**; double-click a slider to return it to its default.

| Control | Range | What it does |
| --- | --- | --- |
| Amount | 0 to 150 | Strength of the unsharp mask: gain = Amount / 100 x 1.2 (40 = 0.48, 150 = 1.8). 0 does nothing. |
| Radius | 0.5 to 3.0 px | Width of the blur the detail is taken from, **in pixels of the full-size file**. A reduced preview scales the radius with its size, so the preview shows the same detail as the export (it no longer looks weaker). |
| Detail | 0 to 100 | Low values damp strong edges so halos stay small and mainly fine texture is sharpened; 100 is a plain unsharp mask with no damping. |
| Masking | 0 to 100 | 0 sharpens everywhere; higher values restrict the effect to stronger edges and leave flat areas and noise alone. |

How it works: only the luminance is changed (in linear light), then the colour channels are scaled by the same factor, so there are no colour fringes or hue shifts. Detail is `h = (Y - blur) / (blur + 0.02)` softly clipped to `h t / (t + |h|)`, with the threshold `t` growing from 0.05 (Detail 0) to unlimited (Detail 100); Masking is a smoothstep of the edge strength (gradient of the blurred luminance times the radius, relative to the local brightness) that opens at 6.25 % x Masking and is fully open at 25 % x Masking. A connected Amount map still scales the effect per pixel (CPU).

Older projects: Amount 0..3 / Radius in per mille of the long edge / Threshold are converted when a file is opened (graph format 9): Amount x 166.7 (same small-detail gain), Radius x 6 px (for a 24 MP file), Threshold x 100 as Masking, Detail 33. A node that was at its old defaults (Amount 0) stays off. The look is close, not identical, because the algorithm changed.

## Keywords

Every image can carry keywords (Stichwörter). They are stored in the project file (format 3, one row per
image and keyword, see [project file format](project-format.md)) and never written to the source files.

- **Form.** A keyword is text or a hierarchical path `Parent|Child` (Lightroom's convention). The case you
  type is kept, keywords are compared case-insensitively, and an image never holds the same keyword twice.
- **Panel.** Under the filmstrip list the *Keywords* panel shows the keywords of the selected images as a
  tree with counts ("3 of 5" when several images are selected). Select several images with Ctrl+click
  (toggle) or Shift+click (range). Type in the add field and press Enter to add to all selected images
  (several keywords separated by commas; `Parent|Child` makes levels); suggestions from every keyword of the
  project appear while you type (Tab completes the first). **K** moves the cursor into the add field (when
  no other text field has the focus). The x button removes a keyword and everything below it from the
  selected images; the right-click menu renames a keyword in the whole project (its children follow;
  renaming into an existing keyword merges them) or removes only that level.
- **Filter.** The *Keywords* button in the filmstrip header filters the list by keywords: any or all of the
  checked keywords (a parent finds its children), or only images without keywords.
- **Graph.** The Metadata Filter node has the key *Keyword* with the tests *contains* /
  *does not contain* (see [node reference](node_structure.md)).
- **XMP import** (File > Import ratings and keywords from XMP) reads `dc:subject` and
  `lr:hierarchicalSubject` from sidecars and embedded packets and adds them to the images (*Merge keywords*,
  on by default; nothing is removed; "Only images I have not rated here" protects the rating, flag and label of rated
  images only: their keywords are merged all the same).
  **Adobe XMP sidecar** export writes the keywords too (`dc:subject` with the last levels and
  `lr:hierarchicalSubject` with the paths); it still skips existing sidecars and refuses source folders.
- **Export.** Which metadata an export writes is decided by a **Metadata** node in front of the Export (see below); without one the Export keeps the keywords, as an
  XMP packet into JPEG, PNG, TIFF and WebP files (not AVIF or EXR; details in [node reference](node_structure.md)), and the
  file name token `{keywords}` (`untagged` when an image has no keywords or they leave no usable name, so a
  keyword never stops a batch). A JPEG holds about 64 KB of XMP: if a huge list does not fit, the keywords
  at the end of the sorted list are left out and the export reports "N keywords not embedded (JPEG XMP
  limit)". Limitation: HEIC exports carry no keywords yet (Windows encoder path).
- **Undo.** Like ratings, flags and labels, keyword edits are not part of the graph's undo/redo; they are
  edits of the project data and mark the project as changed.

## Per-node timing

Right-click empty graph canvas and choose **Debug → Show per-node CPU timing** to profile the previews. Each node then shows a
small label just under its bottom-right corner with its exclusive CPU wall time for the
last preview (upstream node evaluation excluded), or **cached** when its result came from
the cache; a group box shows the sum of the nodes inside it. The node taking at least half of the preview's time is red, one taking at least
a fifth is amber. Hover a label for the exact time, its share, and the number of
computations and result-cache hits. Cache hits are reported separately,
not as operation timings. Times include evaluation overhead and are diagnostic, not a
benchmark. The GPU tail (pointwise and neighbourhood operations) has no per-node GPU timings; a GPU-resident
base or Develop pre-tone base may not appear. **Hide per-node CPU timing** turns the
per-node timing clocks off again. Overlay, histogram, and scope work is not included.

## Build number and About

The right end of the status bar shows the build (`2612.14 · b1d36cf`: version, short commit). Click it, or choose **About RawGraph** in the app menu, to open the About dialog with the full commit, branch, commit date, build type and platform. Click a row to copy its value, **Copy all** copies every line, and Esc closes the dialog. Quote it when reporting a problem.

## Saving

Live Save is always on; there is no switch for it. Edits are written to the project library about 1.5 s after you stop (at most every 10 s while you keep editing, never during a slider drag). Switching projects and closing write pending edits first, and **Ctrl+S** saves immediately. Hover the save label in the status bar for the last write and unsaved edits. View → Settings → Saving only has **Always rewrite the whole project file**. An old `live_save` entry in `settings.json` is ignored and dropped the next time settings are written.

## What RawGraph remembers

View settings are remembered across restarts and are the same in every project (they are stored in `layout.json` in the app's data folder, `%LOCALAPPDATA%\rawgraph` on Windows, about a second after the last change and when the window closes). Remembered: the panel layout (which panels are open, splitter positions, the main window's size and display), viewer zoom options and colour management, the Scopes setup, workspaces; the **Stats** panel's views (Timeline, Scatter), the Timeline view's breakdown, Stacked / Lanes, bin size, Gap compression switch and threshold, the Scatter view's X, Y and colour (settings saved by older versions are converted once: the old Scatter style opens the Scatter view, an old non-time X axis opens the Scatter view as a histogram, an old capture-time Timeline opens the Timeline view); the **gallery**'s sort and direction and every filter (stars, flag, colour label, flash, name, ISO from / to, keywords with Any / All and No keywords, Best of each group, View → Show missing files only); the **Metadata** panel's All fields and Raw tags switches; View → Show mask overlay. Because the gallery filters are global, a keyword filter can name keywords the open project does not have; the gallery is then empty and shows the filter as active, and **Clear filters** brings everything back. Not remembered (they start fresh each time): the selection and the viewed image (each project remembers its own), the Stats panel's range filter, zoom and hidden legend keys, Show similar, the Metadata search text, the viewer's display exposure (starts at 0 EV) and compare mode, and the options of dialogs such as Export, Rename and XMP import. Gap compression is off until you turn it on.

## Panel buttons

The right end of the menu bar has five toggle buttons: **Gallery**, **Controls** (the node's parameters, formerly called the Inspector), **Metadata**, **Scopes** (crosshair icon) and **Stats** (formerly Timeline), followed by the **Clean feed** button. In a window at least 1400 px wide each toggle shows its name next to the icon; in a narrower window the buttons show only their icons and the name appears as a tooltip when you hover one. A button is bright (with an underline) while its panel is open; a click opens or closes it, and a closed panel gives its space back. The buttons never move.

- Gallery, Metadata and Controls are the same switches as View → Workspace → Panels and are saved with workspaces. Metadata docks at the top of the left column, above the Gallery (alone, either one fills the column).
- Scopes follow View → Scopes position: turning them off hides them, turning them on puts them back where they were (bottom right, right column or separate window).

## Menu commands and keyboard shortcuts

Help → Keyboard shortcuts lists every key the app handles. Window-wide: **Ctrl+N** new project, **Ctrl+S** save, **Ctrl+Shift+O** open folder, **Ctrl+Shift+D / C / K** detached viewer, clean feed, scopes window, **Ctrl+Q** quit, **K** puts the cursor in the keyword field (with an image selected; with a Timelapse node selected K stays its keyframe key). In the node graph: **V** views the selected node, **F** frames all nodes.

- **File → Open folder…** gives the folder to the selected Source (otherwise to a Source without a folder, otherwise to a new Source) with subfolders included; the folder is scanned in the background. **Library → Last scan report** shows the counts of the last finished scan and the files that could not be read.
- **File → Import graph… / Export graph…** read and write the graph alone as `*.rawgraph.json`. An import replaces the graph of the open project (one undo step); a damaged group structure is repaired and the status bar says so.
- **File → Open demo images** opens the project "Demo images" with three synthetic test pictures (linear, with values above 1.0), written once as float TIFF into the `demo` folder next to the library.
- **File → Clear thumbnail cache…** asks first and then deletes the thumbnails kept on disk; they are made again when needed.
- **View → Fit** is the viewer's Ctrl+0.

## Workspaces and display layouts

A **workspace** is the layout of the main window (which panels are visible and how large they are) plus the secondary windows with the display each one wants. There are three kinds of secondary window: the **Viewer** of the dual workspace, the **Scopes** window and the **Clean feed**. Choose one under **View → Workspace**:

| Preset | Shortcut | Windows |
| --- | --- | --- |
| Single | Ctrl+Alt+1 | Main window only (viewer, graph, Controls, docked scopes) |
| Dual | Ctrl+Alt+2 | Viewer fullscreen on display 2; graph, gallery and Controls on display 1 |
| Dual + Scopes | Ctrl+Alt+3 | Dual, scopes window on display 3 (the docked scopes give the viewer room back) |
| Dual + Scopes + Clean Feed | Ctrl+Alt+4 | Dual, scopes on display 3, clean feed fullscreen on display 4 |
| Clean Feed only | Ctrl+Alt+5 | Single, clean feed fullscreen on display 2 |

Display 1 is the display of the main window; displays 2, 3 and 4 are the other displays from left to right. Ctrl+Alt+digit is checked before viewer zoom shortcuts; Ctrl+Shift+D (detached viewer), Ctrl+Shift+K (scopes window) and Ctrl+Shift+C (clean feed) toggle single windows (the same as the View menu entries). Ctrl+Alt+1..5 work on German and Austrian layouts as well: the right Alt key (AltGr) does not trigger them, and the left Ctrl+Alt+digit types nothing.

- **Save workspace as...** stores the current panel sizes, panel visibility (View → Workspace → Panels: Gallery, Metadata, Controls, node graph; the top-right buttons change the same flags) and the open windows with their displays under a name. **Manage workspaces...** renames and deletes saved workspaces and picks the **default** workspace used at start. Without a default, RawGraph starts with the workspace of the last session, including windows opened or closed by hand. Saved workspaces live with the application settings.
- **View → Workspace → Window displays** sends a window to a specific display or back to "Automatic" (its slot). The same choice is under **View → Clean feed display**; it is remembered for the next time the window opens.
- `--workspace <name>` starts in a preset (`single`, `dual`, `dual-scopes`, `dual-scopes-clean`, `clean-feed`) or a saved workspace (case-insensitive); an unknown name is reported and the normal start workspace is used. `--clean-feed` and `--scopes` add to the chosen workspace. Screenshot and benchmark runs do not read the settings, so they only know the presets.
- **Benchmarks and frame dump** (command line, no settings, no splash, exit when done; details and exit codes in `docs/performance.md`): `--bench-first-frame <folder> [--runs N] [--uncached] [--bench-out file.csv]` times selection to first picture and to final frame per image; `--bench-gallery <folder> [--bench-out file.csv]` times thumbnail decode and edited tiles without a window; `--open-folder <folder> --dump-frame <path.png> [--select-image N] [--renderer auto|cpu|gpu]` writes the viewer picture itself (GPU texture or CPU pixels) as a PNG. `--preview-size <px>` sets the proxy size for these runs and `--data-dir <folder>` keeps their caches (otherwise a temporary folder is used and removed). The examples `gentest` and `pngdiff` of `rawgraph-io` make a test picture and compare two PNGs.
- The **Scopes window** uses the same controls as the docked scopes. Choose one pane, two side by side, a 2×2 grid, four stacked, or a 3×3 grid. Use each pane’s selector and settings button to choose and configure its histogram, waveform, parade, vectorscope or frequency scope. The 2×2, row, column and 3×3 layouts show the four classic scopes; the frequency scope is chosen in a pane selector or with the single-scope layout. The same scope can appear in multiple panes with different settings, and each pane can be reset independently. Switching layouts keeps the settings of hidden panes during the session. Scopes follow Single View or the Primary pane in Split View. Closing the window (Escape, F11 or the close button) docks the scopes again.

**Displays.** winit reports a name, a resolution and a position for every monitor; RawGraph remembers exactly these in a saved workspace. A remembered display is matched in this order: exact (name, resolution and position), the same physical monitor (device identity, see below), the same name (same resolution first, then the nearest position), the same resolution, otherwise missing. No display is given to two windows by a loose match, and a window opened by hand always takes a display no other window uses. The built-in presets use the display slots above (slot n starts at the n-th other display and moves on to the next free one) and therefore work on any setup.

- **Windows:** winit's monitor name is the GDI name (`\\.\DISPLAY1`), which says nothing about the monitor and can be renumbered after docking, undocking or a restart. RawGraph therefore asks the display configuration API (`QueryDisplayConfig`, `DisplayConfigGetDeviceInfo`) for each monitor's friendly name (shown in the menus) and its device path, and remembers the device path as the identity. Two identical monitors are told apart by that path, also when their positions were swapped. If the API fails, the GDI name is used and the rules for the other systems apply.
- **macOS and Linux:** there is no device identity. Identical monitors (same model, same resolution) can only be told apart by their position. If you swap two identical monitors in the display settings, a remembered display therefore matches the monitor now sitting at the old position: the windows swap displays with it. Different models are never confused. A display that only changes its position or resolution is recognised as the same one when no other connected monitor has its name; otherwise it counts as a move.
- Names are as the window system reports them (on Linux the output name such as `DP-1`, which can also change between ports).

**Display loss.** While a workspace has secondary windows RawGraph looks at the display list every 2 seconds (without secondary windows every second, only when the interface is updated anyway). The windows are placed again when the list of displays or the primary display changes, or when the editor has stayed on another display for a second (the slots count from the editor's display). If a window's display is missing at start or disappears, the window moves to another free display (the one its slot or remembered display asks for first). When no display is free, the Viewer and the Scopes window move to the primary display (without a primary display, as on Wayland, to the display of the editor) as ordinary movable windows (a fullscreen viewer does not cover the editor), keep their contents and state, and a status message plus a "display missing" note in the status bar says so; the clean feed closes instead with the status "Clean feed: no free display". The intended layout is kept: when the display returns, or a matching display appears, the window moves back and becomes fullscreen again. A clean feed in this state is not raised over the editor. Closing a window removes it from the workspace. Workspaces are stored as their own JSON entry in the settings; an entry that cannot be read (for example written by a newer version) is dropped without touching the others or any other setting.

**Display changes.** Plugging or unplugging a monitor, docking, or changing a resolution or scale moves an output window (Viewer, Scopes window, clean feed) only when it has to:

| Situation | Viewer / clean feed (fullscreen) | Scopes window |
|---|---|---|
| Its display is still connected, also renumbered, moved or at another resolution | stays; a fullscreen window takes the display's new bounds | stays |
| Its display is gone | moves to a free display; none free: Viewer on the primary display, clean feed closes | moves to a free display, else to the primary display |
| Its display is now the editor's (the system moved the editor there) | moves to a free display; none free: as above | stays |
| Another fullscreen output sits on the same display | the Viewer stays, the clean feed moves | moves away from a fullscreen output, next to the editor when nothing else is free |

A display is recognised by its device identity on Windows (so renumbering after docking does not count as a change), elsewhere by name, then name plus position or resolution. A clean feed moved by the system is not taken as your display choice; only picking another display in its menu is.

Platform notes: placement uses the monitor list of winit, so it depends on what the window system exposes. Windows, macOS and X11 give names, sizes and positions; the window positions are converted with the scale of the window at the time of the move, so mixed scale factors (for example 150 % and 100 %) and a changed zoom place windows correctly. On Wayland compositors applications cannot set window positions, so windows may open where the compositor decides; fullscreen on a chosen display usually works. Only Windows has been tried on a real multi-monitor machine (identity lookup, display list); moving windows between displays and unplugging displays has not been tried on real hardware on any system; the matching and fallback rules are unit-tested with simulated monitor lists on every platform.

## Frequency scope

The **Frequency** scope (pane selector: *Freq*) measures how much fine detail and how much noise the picture holds. It is heavier than the other scopes, so it is only computed while a pane shows it, and it always reads every pixel of the analysed picture (never every 2nd or 4th).

- **Curve:** how strong the picture is at each spatial frequency, from coarse structure on the left to the finest detail the pixels can hold on the right (100 % = Nyquist, 0.5 cycles per pixel; the right label also gives the line pairs across the long side). The height is a logarithmic amplitude in 10-bit codes (0.1 to 1000), averaged over up to 48 tiles spread over the picture. A photo falls from left to right; hover for frequency and amplitude. *Chroma* in the pane settings adds the Cb and Cr curves.
- **Noise floor:** the dashed line is the luma noise (standard deviation in 10-bit codes), estimated from the flattest areas, so edges and texture do not count; clipped areas are skipped. The readout row gives it for Y, Cb and Cr. White noise reads the same level at every frequency, so the right end of a noisy image flattens onto this line.
- **Resolution marker:** the vertical line is the highest frequency at which detail is still clearly above the noise (twice its level, at least 0.6 codes), also given as a percentage of Nyquist. A soft lens, blur or heavy noise reduction moves it left; noise moves the floor up and it moves left too.
- **Over-sharpening:** a bump in the curve just before the resolution marker, higher than the trend towards it, is sharpening halos; a curve that rises towards the right is noise or aliasing.
- **2D spectrum** (*View: 2D*): the same analysis as a greyscale picture with zero frequency in the centre, brightness = log amplitude between the 2nd and 99.8th percentile. Bright stripes through the centre mean motion or directional blur (perpendicular to the blur); a regular grid of dots at 8 or 16 pixel spacing means JPEG blocks; isolated bright spikes mean pattern noise or moiré.

**Sampling and stale scopes.** The scopes always analyse the whole picture at full resolution, whatever the viewer's zoom or pan: zooming in or out, or moving the picture, never changes them. While you drag a slider (or the picture is still being made) they follow the viewer's picture so they stay live, and about a third of a second after the picture comes to rest they refine to the full-resolution analysis. Next to the layout buttons the scopes say how many pixels they analysed ("scopes: all pixels", "scopes: every 2nd pixel", "every 4th": the working resolution Full / Half / Quarter of the scopes menu, applied to the full-resolution picture; hover for details). While the viewer moves to another image and its picture is not ready yet, the scopes are dimmed with "Scopes of the last image shown" until the new picture's scopes arrive.

**Status bar.** After each frame the status bar shows "cache N hits / M misses": how many decoded pictures the frame took from memory and how many it decoded from the file (shown when the frame needed any). While a workspace window sits on the primary display because its display is gone, an amber "display missing" note stays in the status bar; hover it for the windows concerned.

The measure is relative to the analysed picture, which is the photo at full resolution once the picture rests (while you drag a slider it is the viewer's preview, 2560 px on the long side by default): "measured at 6000×4000" is shown under the curve. A 2× smaller picture reads twice the resolution percentage for the same real detail.

## Clean feed

Open **View → Clean feed** for a fullscreen, image-only output. It shows
the current preview aspect-fitted on black and hides when RawGraph loses focus.
The Dual Screen viewer stays fullscreen and does not hide on focus loss.
Neither output adds a Windows taskbar entry. Press
**Escape** (or F11) while the feed has focus to close it; the editor stays open.
Choose a display under **View → Clean feed display**, before or while it is open
(see Workspaces above for how a missing display is handled). Placement depends on the
OS/window manager; verify it on your display setup, especially on Wayland.

**Initial view.** When a project or a group opens, the node graph is fitted to the panel but never magnified: a small graph is shown centred at 100 %, a larger one is shrunk until it fits, down to 65 %; a graph that still does not fit starts at its top-left corner and you pan to the rest. Until you scroll or zoom, resizing the panel fits again. **Fit** uses the same rule (at most 100 %); Ctrl+scroll zooms further in or out.

Drop a folder onto the graph to create a Source there and scan that folder. The ghost wire previews the nearest compatible input within about 0.6 of a card width of the ghost's output (the reach scales with zoom, like the cards). If the input accepts multiple Sources, dropping adds a wire alongside the existing ones. Occupied single-connection inputs are skipped. One Undo restores the previous graph. In the Slint app, dragging folders or files from the file manager over the graph shows a ghost Source card under the cursor with a preview wire to the input it would connect to; dropping creates the Source and connects it (one Undo step), and a drop outside the graph creates it unconnected. Viewer pinning, resets, and delete actions use icons with descriptive tooltips.

## Multiple image inputs

Connect multiple Sources or edit branches to the same ordinary image input. The node processes their combined collection; if an image arrives more than once, the first connected branch carrying it supplies its pixels. Use Merge for explicit filename collision rules. Exposed control inputs and the individual Merge and Layer ports accept one wire each.

Drag a node with a free main image input and a single main output over a wire. The target wire highlights green; release to insert the node into that exact connection. Other wires stay intact, and one Undo restores both the wire and the node's original position. A multi-node drag only moves the selection. **Inserted nodes make room:** if the inserted node does not fit with a normal gap before the node it now feeds, that node and everything downstream of it on the same level shift right together (each once, so the chain keeps its spacing); a node dropped on top of the node feeding it moves right until it clears it; upstream nodes never move, and unrelated nodes move right or down, whichever is shorter, only to avoid overlapping the shifted ones. The same applies to every insert from the add-node prompt into a wire or after a node (**Ctrl+Space**). The shift is part of the same Undo step.

To insert a new node instead, click a wire and press **Ctrl+Space** to search for a compatible node. Escape cancels the search without changing the graph. Double-click a wire to disconnect it.

**Append after a node.** Select a node and press **Ctrl+Space**: the add-node prompt offers the kinds that accept that node's output, and the chosen node is placed right of it, wired from the output you last dragged a wire from (else its first image output) to its first matching input. Whatever that output fed before now hangs off the new node's output instead (insert after); a node without a matching output, such as Export, is added next to them. With nothing selected Ctrl+Space works like **Tab** (add at the pointer). Plain **Space** still pans.

**Ghost of the node to add.** While the add-node prompt is open (Tab, Ctrl+Space, double-click on empty canvas, or a wire dragged into empty space), a translucent box with a dashed outline shows where the highlighted entry will be placed, with its name and the wires it will get; nodes it would push aside show a dashed outline at their new place. Up / Down moves the highlight and the ghost follows; the prompt opens just below the ghost. Escape or a click outside removes it without changing the graph. Custom nodes and recipes show a plain box at the place.

**Search words.** The prompt also finds nodes by other common names: *split*, *filter*, *range* or *sort out* find **Metadata Filter**; *crop*, *rotate*, *straighten* or *flip* find **Crop / Rotate**; *brightness* finds **Exposure**, *blur* finds **Filter**, *temperature* finds **White Balance**, *denoise*, *monochrome*, *texture*, *blend*, *heal* and others find their nodes. Name matches come first.

**Align and distribute.** With two or more nodes selected, **Shift+H** puts them in one row (on the horizontal centre line of the primary selected node, the one clicked last) and **Shift+V** in one column (its vertical centre line). Right-click → *Align* and the Graph menu also have *Distribute horizontally / vertically* (three or more nodes): equal spacing between the outermost two, which stay. Each is one Undo step.

**Which wires march.** The wires that bring data to the viewed node show marching dashes. With an image selected, only the wires that carry *that image* march; the other wires into the viewed node are drawn dimmer and do not move. A Metadata Filter sends each image through one output only (a range or Unmatched), a Merge takes it from the input that supplies it, a Layer takes each layer's picture from its own input, a bypassed node only from its pass-through input, and mask inputs carry the same image (or the one picture a single-image source makes). Without a selected image, or when the viewed node does not show it, every wire into the viewed node marches.

**Take a node out of a chain.** Hold **Shift** and drag a node (or a selection) to pull it out of its wires: the nodes before and after it are joined at once, and you can drop it on another wire to insert it there (a plain Shift+click still toggles the selection). Only the main image input is bridged; mask and control inputs are just disconnected. **Backspace** deletes the selected nodes and joins their neighbours (right-click → *Delete, keep connection*, or Edit → *Delete, keep connections*); **Del** deletes them and leaves the wires open. Each gesture is one Undo step.

## RAW input exposure

RAW decoding applies DNG BaselineExposure when present (otherwise +0.35 EV),
plus the existing +1.6 EV rendering offset, once at input for both preview and
export. Rendered inputs receive neither gain. White balance remains separate.
Develop exposure is an additional editable adjustment; a neutral Develop does
not add input gain again. Older projects still load, but their per-Develop
baseline toggle, default and brightness overrides are ignored, including
individual-image overrides. Projects using non-default values or multiple
Develop nodes can therefore render differently; use visible Develop exposure
adjustments to recreate any desired compensation.

The inset blue **+** tab at the left of the title bar adds supported input maps (the same list is under **Add Input** in the node's right-click menu). Each added input appears on the left edge beside its parameter name and value, even when the value is at its default. The inset red **+** tab at the far right, beyond the A/I badge, adds output channel aliases (Luma, R, G, B, A; also **Add Output** in the right-click menu) as labelled rows on the right edge. Right-click an added port to remove it. Each addition and removal is one undo step.

**Node boxes.** Under its ports a box shows up to four parameter rows: its added inputs first, then the settings that differ from their defaults, with "… +n" when more are changed (values in orange are the shown photo's own values in Individual mode). A Source shows its folder or file count, an Export node its output folder, a group box its published parameters. The title bar shows **A** (All) or **I** (Individual) for the node's mode and, in Individual mode, how many photos have their own values; hover them for an explanation. An amber warning triangle marks a node that cannot evaluate (for example an Export without an output folder or an unconnected input); hover it for the reason. A problem inside a closed group shows on the group box as "Inside the group, …". The badges are left out when the graph is zoomed far out.

**Copy and paste.** Ctrl+C copies the selected nodes (with the wires between them, without per-photo values) as text to the system clipboard, so Ctrl+V pastes them into another project or another RawGraph window; nodes copied by the earlier RawGraph versions paste too. Without a usable system clipboard the copy stays inside this window. A paste is one undo step.

## Source nodes

A new Source, including the starter Source, supplies no images until you choose a folder. Clearing the folder makes it empty again. **File → Open folder** assigns the path to a Source before scanning; it does not create an input shared by all nodes. Older saved Sources with no folder setting retain their catalog-wide behavior so saved graphs keep their inputs.

The Source count updates as files are discovered. Images appear in the gallery
while the folder is still being read, a few hundred at a time, so the first
thumbnails show within a fraction of a second even for thousands of files on a
network drive; the status bar says "Listing *folder*: 1,200 files…". The folder
of the Source you are looking at is read first, then the folders of the other
Sources, then the project's older folders, and every folder is read before any
file is opened. Capture details from the file headers ("Reading capture data
1,200 / 3,500") and content hashes ("Indexing 304 / 6,785") follow in the
background, at low priority and visible rows first; that is all the scan reads.
White balance as shot, baseline exposure, camera angles and the developed size
are read afterwards by the background analysis together with the content values,
from the same single file open (one status bar line, "Analysing …", see
[Content metadata](#content-metadata)). **Capture date** uses file
modification time until an EXIF date is available. Cancelling keeps the listed
images and a subsequent scan can finish pending work. A file with exactly the
byte size of a catalog image might be that image renamed or moved: it joins the
gallery only when the folder has been read to the end, and if the catalog image
is gone, only after its hash is checked, so edits and graph references keep the
original identity.

**New files.** Source folders are watched: a file you copy or save into the
folder of a Source appears in its gallery within about a second, immediately
on local drives and within about 2 s on network shares that do not send change
notifications (the folder of the Source you are looking at is checked every
2 s, other Sources' folders every 5 s, older project folders every minute).
This also happens while a scan or the hashing of another folder is running;
only the new files are read, not the whole folder again. A file that is still
being copied shows as a pending tile at once; its capture data and hash are
read once its size and time have stayed the same for about 1.5 s. Files that
are deleted or moved away are marked missing, as before.

**Picking single images.** Select a Source and the gallery shows its images. Hover a tile to get a tick box at its top left; click it (or right-click and choose **Exclude from this Source**) to leave that image out. With several tiles selected, the menu entry and the box act on all of them. **Space** toggles the selected images (when one of them is excluded, Space takes them back in). An excluded image stays in the gallery while the Source is selected, dimmed with an empty box, so you can take it back in with a click on the box, Space or **Include in this Source**; nodes downstream no longer get it. The card reads "12 images · 3 excluded · 2 added files"; **Include all again** takes every excluded image back in. The node box shows the folder name followed by " − 3" for 3 excluded images. Each action is one undo step.

**Adding files.** **Add files…** in the Source card picks image files (RAW and rendered formats) and adds them to the Source, whatever folder they are in. You can also drag image files from the file manager: onto empty canvas they make a new Source of exactly those files (its box says "12 files"); onto a Source, or onto the gallery while a Source is selected, they join that Source. A dropped file that lies in the Source's folder and was excluded is included again instead. Files that are not images are skipped, and the status bar says "N files skipped (not images)". Dropping folders works as before; in a mixed drop the folders are handled as before and the files as above. Added files are listed at once and hashed and read in the background, like the files of a folder. The Source remembers files and exclusions by path, so they survive a re-import or relink; a Source with no folder and some files holds exactly those files (not every image).

**Missing files.** An image whose file is gone (deleted, moved outside RawGraph, or on a drive that is not connected) keeps its place in the project and shows a red MISSING badge in the gallery; its ratings and edits stay until you remove it, and it comes back by itself when the file is there again at the next folder check. To clean up, select a Source: when some of its images are missing, its card has a **Remove 15 missing images** button (hidden when there are none). It counts the images the Source lists, including subfolders when **Include subfolders** is on, its added files and its excluded images, but not missing images of other Sources' folders; the count follows each folder check. The button asks first (*Remove 15 missing images from the project? Ratings and edits of these images are lost.* **Remove** / **Cancel**) because removal is not undoable; the status bar then says "Removed 15 missing images from the project (files untouched)". The same removal works for any selection: **View → Show missing files only**, select the tiles, right-click → **Remove from project**. Files on disk are never touched, and only images whose file is missing are removed. While a batch rename runs, or one of this project was interrupted (its files only look missing until it is recovered), removal is refused with a status message.

## Controls panel details

- **Reset this image.** In Individual mode the line under the All | Individual switch has **Reset this image**: the image drops its own values (and curves, strokes and other data) and inherits the All values again. It is greyed out while the image has none. One undo step.
- **White Balance.** Under the mode icons, "As shot: 5250 K, tint +8" shows the camera's values ("As shot: unknown — using 6500 K" without them). For JPEG / PNG / TIFF the card also says that the white balance is already baked in and shows the file's colour profile ("Colour profile: sRGB", "untagged — treated as sRGB", or a warning when an embedded profile cannot be used). A Source shows the same profile line for a rendered file.
- **Notes.** Noise Reduction with ISO adaptive on shows "ISO 3200 -> strength x 1.13" for the image. Sharpen shows a note that Radius is in full-size pixels and scaled in the preview; Clarity / Texture says it runs on the CPU; Filter explains High pass and the Add Input maps.
- **Curves.** The L tab shows the luminance histogram of the picture entering the node behind the curve (on the curve's own axis; it is worked out on a background thread at preview size, the viewer render is not involved). A selected point gets **In** and **Out** fields (0..1; Enter or leaving the field applies, Esc restores).
- **Colour picker.** Below the hex field: **R G B** (0..255) and **H S V** (H 0..360, S and V 0..100) fields. Enter or leaving the field applies; out-of-range values are clamped.
- **Group edit mode.** Drag an entry by its handle onto another entry to move it there (the arrows still move one step). **Add node section…** lists the nodes inside the group that are not published as a whole section yet. Open / closed sections and edit mode are remembered per project and group (`group-controls.json` in the data folder).
- **Develop group, White Balance.** The White Balance section of the Develop group shows the same mode icons, Absolute | Relative switch, **Pick** (eyedropper; Pick neutral, also with the group selected) and as-shot lines as the White Balance node (Temperature and Tint stay normal rows below).
- **White Balance sliders.** Temperature and Tint always show the values in effect, in the node's card and in the Develop group: a preset's values (Tungsten: 2850 K, tint 0) as soon as it is clicked, Custom's own values, and for **As shot** the camera values of the image on screen (6500 K without one). Temperature is shown in whole kelvin, Tint with at most one decimal. In All mode As shot uses each image's own camera values, so the two sliders are drawn dimmed with "(per image)" after their label; dragging or typing a value still works: it switches to Custom with that value for all images and the sliders become active again. In Individual mode the sliders are active and show the selected image's camera values. Relative mode shows its stored shifts as before.
- **Export node HEIC.** With format HEIC the card says while the encoder check runs and, when this computer cannot write HEIC, why; **Check HEIC again** probes the encoder at once (a failed check is also repeated after 30 seconds).

## Groups and custom nodes

**Individual mode and the gallery selection.** With several photos selected in the gallery (Ctrl/Shift+click), a Controls edit in Individual mode is written to every selected photo: only the setting you changed (slider, checkbox, drop-down, picture buttons, Layer rows, Export switches), never a copy of the other settings, so each photo keeps its other own values; "Reset group", "Reset this image" and a double-click reset follow the selection too, and the whole edit is one undo step. Photos that are not selected are never touched, and All mode and a single selection behave as before. Curves, brush strokes, the crop tool and other structured data still edit the photo on screen only.

**Group.** Select nodes and press **Ctrl+G** (Edit > Group selection): they collapse into one Group box. A wire that crosses the selection becomes a port of the box (labelled from the inner port, e.g. "Exposure: Images", top to bottom); wires inside stay inside. An inner input that is required and not yet connected also becomes a port, and a group with no outgoing wire gets the end of its chain as its output, so it can be viewed. **Ctrl+Shift+G** ungroups: the nodes come back at their positions with every wire, value and Individual value as before (a group followed by an ungroup is the identical graph).

**Open and leave.** Double-click or **Enter** opens the selected group; the breadcrumb bar ("Graph > Group > ...") and **Esc** go back up. The open group shows its inner nodes with a "Group inputs" and a "Group outputs" stub; right-click an inner port to "Expose as group input / output", right-click a stub port to remove it. Nodes added, pasted or inserted while a group is open belong to it. Groups nest (up to 16 levels). Rename and colour a group from its context menu; delete, copy, paste and duplicate take the whole group with everything inside. Every operation is one undo step.

**Published parameters.** In Controls of an inner node, right-click a parameter (its label, checkbox or combo box) and choose "Publish to group" with a label you can edit; "Unpublish" removes it. Published parameters show on the group box and in the group's Controls, where their widgets edit the inner parameter directly with the inner node's own All / Individual mode. A group that sits inside another group keeps its published parameters when the outer group is made or dissolved; the parameters published on a group itself end with that group when it is ungrouped (the values stay in the inner nodes).

**Evaluation.** Groups are an overlay: the nodes inside keep their ids and wires, and the evaluator sees the same graph as before, so caches, fingerprints, Individual values keyed by node and the GPU tail plan do not change when a selection is only grouped or ungrouped (tested: identical fingerprints, plans and bit-identical renders). Viewing a group shows the node behind its first output port (when that port is a Split range or an output alias, the picture, the member list and the fingerprint follow exactly that port); a group without any output port shows "This group has no output" and is never evaluated itself. Inner nodes can be selected, viewed and pinned while their group is open. Collections, Merge, Layer and Split work inside groups. A validation problem inside a closed group shows as the warning badge of the group box.

**Custom nodes.** Right-click a group > "Save group as custom node..." stores it with a name and description as `<name>.rawgraph-macro.json` in the recipes folder (the file extension keeps its old name, so existing files still load; group, inner nodes, All values, ports, published parameters; no per-image values). Custom nodes appear in the add-node menu and the Tab search under "Custom nodes", and in Manage recipes (insert, export, import, delete). **Inserting a custom node makes an independent copy: later edits of the custom node file do not update groups that were inserted earlier**, and the copy remembers the custom node name only as a note. Custom node files are versioned (format 1) and validated on load like recipes.

**Format.** Graph format 6 and sub-graph format 5 store group nodes; a group node has no wires of its own, its definition lists its members, ports and published parameters, and wires are always stored between real nodes. Files of format 5 (keywords) and older contain no groups and load as they are (only the format number changes on the next save). On load, group structures are checked: members and port targets exist and lie inside the group, no node is in two groups, groups do not contain themselves, port and published entries are unique and name real ports and parameters, and every wire across a group boundary has a port. Project files and history snapshots are repaired instead of refused when their group structure is damaged: members, ports and published entries that do not exist or repeat are dropped, missing boundary ports are added, bad names are cleaned, and empty, cyclic or too deeply nested groups are dissolved (their nodes stay); every kind of repair adds a note to the project's migration notes (status bar) and the picture does not change. Custom nodes, recipes and pasted text stay strict and are refused. A custom node file holds at most 2000 nodes and 8 MB. Node ids are never reused, so ungrouping does not hand a group's id to the next new node. Older builds: a build that knows format 5 but not groups refuses every file of format 6, with or without groups, as written by a newer version (it does not drop the groups or save over the file). Nothing of the file is changed by opening it in an older build. Format step: `groups_step` in `migrate.rs`.

Command line (screenshots): `--select-nodes 2,3 --group-nodes <name> --publish <node>:<param>[:<label>] --open-group <node> --save-macro <name>`.

## Develop local tone

Develop's Lights, Shadows, White and Black use local tone processing by default.
A two-scale edge-aware base (guided filters at 2 % and 5 % of the long edge, in
log stops, estimated on a 512 px grid so the preview, thumbnails and the full-size
export see the same neighbourhood) drives the Lights/Shadows gains: texture inside
a region keeps its contrast, strong edges do not halo. White and Black act on the
endpoints. Gains keep hue and RGB ratios and unclipped HDR values; darkened colours
lose a little chroma so recovered highlights do not oversaturate. Each slider is
monotonic and neutral sliders leave the pixels bit-identical.
The **Legacy tone** toggle at the bottom of the Develop controls switches back to
the older pointwise curves. The standalone Highlights / Shadows node is unchanged.
This is a Camera Raw-inspired approximation, not Adobe's algorithm or a parity
claim. In supported viewer graphs the local tone preview uses a GPU pass with a CPU-estimated guidance grid; see [What runs on the GPU](#what-runs-on-the-gpu). Compare representative
reference photos and exports against Camera Raw before drawing quality conclusions.

## Per-pixel image controls

Click the blue title-bar **+** tab to add a control input. Develop exposes Exposure, Contrast, Lights, Shadows, White and Black; Exposure is available on the standalone Exposure node; Contrast, Saturation and Sharpen each expose their amount; Filter exposes Radius and Direction (hue). A connected intensity map scales that slider's effect per pixel: black gives no effect (the parameter's neutral value), white gives the slider value, and values in between interpolate linearly; values outside 0–1 are clamped. The slider still sets the strength. Image inputs use linear ACEScg luminance; use an exposed image channel if you need a particular channel. Both the local tone processing and Legacy tone support these inputs. An unconnected input leaves the slider in control.

Intensity maps are resized to the photo. A control uses the matching photo when present; otherwise a single-image output such as a standalone Generator or Draw applies to every photo. A disjoint multi-image output is ignored. Control images do not enter the main gallery. **View → Show mask overlay** (M) tints the first connected intensity control red without affecting the render, scopes or export.

Graph format 3 removes the Mask category and all fixed mask ports. Use Generator for gradients or radial maps, Draw for painted images, and the image/channel outputs of ordinary nodes for other control maps. Graphs, projects, recipes and copied nodes saved before format 3 are migrated automatically when they are opened; the next save writes the current format (5). Format 4 only marks files written with Develop's Legacy tone toggle: a Develop node in a file of format 3 or older without a stored tone choice keeps the Legacy pointwise curves it was made with. Each change that is not exact is reported once in the status bar (hover for the full list, click to dismiss).

| Old | Format 3 |
|---|---|
| Gradient Mask | Generator, Linear gradient, Output Data (angle, centre and width kept; a hard edge becomes a 1 % transition) |
| Radial Mask | Generator, Radial gradient with a smooth three-stop ramp (centre, radius, feather, invert); unequal Radius X/Y use their geometric mean and the angle is dropped |
| Brush Mask | Draw with the same strokes per photo; an inverted brush gets a Curves node behind it |
| Luminance Mask | Black & White (AP1 luminance) followed by Curves on Red, Green and Blue |
| Mask Adjust | Curves on Red, Green and Blue |
| Mask Combine | Layer (layer 2 stretched, Multiply / Add / Subtract / Lighten / Darken) |
| Hue Mask | no equivalent: removed with the nodes that depended on it; the consumer's slider then applies everywhere |
| Depth Estimate, Normals | Depth Map, Normal Map (the chosen input becomes the image input) |
| Exposure mask, Amount mask, Radius mask, Direction normal | the same parameter exposed as a control input, wired from the migrated node |

Generated maps take the frame (and so the photos) of the nodes they feed, like the old masks did: consumers in one chain of pixel-only nodes share one map framed by the chain's start; a mask used with different frames is copied once per frame, and a consumer behind Crop / Rotate (whose frame comes after the mask) gets its own copy in that frame — check the placement of such copies. A generated map left without an image input is reported. Mask Combine keeps the old clamping to 0..1 (Add is followed by a clamping curve, Subtract becomes a minus min(a, b)). Develop nodes keep their look: the old Tone choice becomes the Legacy tone toggle (files without the choice were Legacy; Local v1 becomes the improved local tone, which can differ slightly), also in graphs saved between the two changes. What stays approximate (each case is reported in a note): an exact result is not possible at the pixel level because the Generator samples pixel edges where the old masks sampled pixel centres (differences of about 0.5 px, visible only at hard edges), hard gradient edges become a 1 % transition, Radial Mask with unequal Radius X/Y uses their geometric mean and drops the angle, curves are sampled with at most 32 points (errors of a few percent at steep edges), pixels of exactly zero luminance are not remapped by a luminance range, per-image Mask Combine modes and per-image Normals input choices are not kept, an exposed Develop or Exposure input that used to map the whole parameter range now scales the slider, and an Exposure that had both an exposed input and a mask port keeps only the mask port. The original graph stays in the project history until it is pruned.

Click the blue title-bar **+** tab on a Filter node and choose **Radius** to drive radius per pixel from image luminance. Black gives no blur and white gives the slider radius, so the slider still sets the maximum radius. Gaussian and Box use the existing multi-level radius approximation; other kernels use the existing bounded spatial sampler. Unsupported controls are not listed.

The **Filter** node offers low pass and high pass with Gaussian (the original three-box approximation), Box (average), Lens Disk, Motion, Radial Zoom, Radial Spin, Diamond, Median, and Bilateral. High pass shows the signed detail around a neutral midpoint; it is not a sharpening operation. Older Blur nodes load as Gaussian low pass. **Display exposure** lives in the viewer bar and affects only the preview and display scopes, not exports.

## Filter motion direction

Expose **Direction (hue)** on Filter using Add Input. Its hue is added to Direction:
red adds 0°, green 120° and blue 240°. Saturation, brightness and alpha do not
change the angle; grey or non-finite RGB adds 0°. The control map is evaluated
as data, so a Generator supplies its chosen colours without display conversion.
Maps are nearest-neighbour scaled; positive Y points down. Motion blur preserves
the source alpha. Other kernels ignore the direction map.

## Adobe XMP export

Choose **Adobe XMP** in an Export node to write ratings and colour labels for the proprietary RAW images that reach it. It writes sidecars to the chosen output folder without rendering or modifying the originals, and skips existing sidecars. Put each sidecar beside its matching RAW before reading metadata in Lightroom Classic or Bridge. Develop adjustments are not exported by this mode.

## Depth Map and Normal Map

**Depth Map** outputs a grayscale relative-depth image (black near, white far; opaque alpha). It runs a bundled CPU model inside RawGraph. The first evaluation downloads the model (about 99 MB, checked by SHA-256) into the application data folder and shows the progress in the status bar; if the download is blocked, the node reports the error and the manual alternative. Later runs need no network. Details: [Depth Map](depth-estimate.md). **Normal Map** defaults to **Model**, estimating camera-facing surface directions with MoGe-2 ViT-B on the CPU. Its separate 419 MB model is downloaded and checksum-verified on first use, with progress and errors in the status bar; Detail trades speed for accuracy. **From height** retains the luminance-as-height method and its Strength, Smoothing and Flip Y controls. Switching an existing Normal Map to From height restores its earlier behaviour. If you want near depth to represent higher terrain, invert luminance before the Normal Map. For predictable numeric heights from Generator, choose Data output. Export via **PNG** with **Bit depth 16-bit** and **Raw values** at Original size to preserve the encoded channels without photo color transforms.

## AI Mask

**AI Mask** (Generators) outputs a grayscale map, white where the **Target** is: Subject, Background, Sky or Person. Wire it into an effect's control input (for example Exposure or Filter radius, via the blue **+** tab) so the effect applies only there. **Quality** sets the model input size (Low, Medium, High; Sky has one fixed size). **Refine edges** snaps the edge to the photo's edges (radius in px, 0 = off), **Invert** flips the map, **Expand / contract** grows or shrinks it and **Feather** softens it; pixel amounts are per 2048 px of long edge and scale with the image.

The models are downloaded on first use (Subject / Background 214 MB, Person 25 MB, Sky 92 MB), checked by SHA-256, with progress in the status bar; later runs need no network, and a blocked download names the manual alternative. Switching Target to another model reloads it. Everything runs on the CPU and can be cancelled. The results are estimates: fine hair, foliage against sky and reflections can be wrong. Models, licences and limits: [AI masks](ai-masks.md). Without the `depth-model` build feature the node reports "AI models not available in this build".

## Stabilize

Add Node -> Geometry -> Stabilize behind a Source that holds the images of a timelapse (a folder, or a Metadata Filter on one shoot). Until the sequence is analysed the images pass through unchanged and the node says so. Open Controls and press **Analyze**: a background job loads every image once at a small size (about 40 ms per image plus the time to load it), shows its progress and can be stopped with **Cancel**; **Continue** picks up after the images already done, **Restart** begins again. The result is saved in the project as one undo step. Changing the smoothing, the edges or the reference afterwards is immediate; changing the images, the settings of the registration (rotation, scale, analysis area, automatic points, reference image) or the points and lines makes the analysis out of date, and the line under Analysis tells you to analyse again. Images that cannot be read or do not fit the others are skipped and listed there. **Mode** *Fix to reference* freezes the picture on the reference image; *Smoothed path* keeps slow camera movement and removes only the shake (set **Smoothing width** in images). Leave **Rotation** on if the camera rolled; turn on **Scale** for zoom or focus breathing. **Edges** *Uniform crop* leaves all images the same, somewhat smaller size without empty corners; the node notes how much is kept (never below half the width; images that would need more are left out of the crop and listed). If something moves in the picture (clouds, water), switch on **Analysis area** and give the rectangle that holds still. In **Individual** mode all images are still analysed as one sequence: the settings of the first image, and the points, lines and analysis of the reference image, apply to the whole sequence. A horizon or a mast can be set as a guide line (kind Horizontal or Vertical) to keep it level or upright; the camera roll stored by Canon, Panasonic, OM System / Olympus and Fujifilm cameras and the gimbal angles of DJI drones only serve as a starting value (projects saved by an older build read these angles from the files once more). Place Stabilize early, before the colour nodes: every change to a node in front of it (white balance, exposure, …) makes the analysis out of date, and until you analyse again the images pass through unstabilised. An update of RawGraph can do the same. An export with an analysis that is missing or out of date writes the images unstabilised and lists a warning in its report. Undo right after an analysis takes the analysis back (Redo restores it).

## Lens Correction

Add Node -> Geometry -> Lens Correction. **Mode** chooses where the correction comes from:

- **Manual**: the Distortion, Vignetting and fringe sliders only.
- **Auto (DNG)**: the correction data stored in a DNG file (Sony DNG, for example); the sliders act on top of it. Files without such data say so.
- **Profile (lensfun)**: for RAW files without embedded data (CR3 first: Canon EOS R5 and R6 with RF lenses and EF lenses through the adapter). RawGraph reads the lens name, the camera body, the focal length and the aperture from the file, finds the lens in the bundled [lensfun](https://lensfun.github.io) database (case-insensitive word match, numbers must agree exactly, a lens of the camera's own mount wins, EF lenses are accepted on RF bodies) and applies its calibration for that focal length and aperture, interpolated like lensfun does (between calibrated focal lengths; vignetting over focal length and aperture, focus at infinity).

New Lens Correction nodes start in **Profile** mode when the selected file is not a DNG, in **Manual** otherwise. Profile mode has the check boxes **Distortion**, **Chromatic aberration** and **Vignetting** (all on) and the sliders **Distortion amount** and **Vignetting amount** (0 to 200 %, 100 % = the profile as calibrated). The line above them names the match, for example `Canon RF 28-70mm F2 L USM at 35 mm, f/2.8 (lensfun)`, or says `No profile for <lens> (lensfun has none)` when the database has no entry (the Sigma 14-24mm F2.8 DG HSM is not in it; the picture then passes through unchanged). Files with no lens name or no focal length are reported the same way.

Like Auto, Profile mode needs the uncropped frame: put the node before Crop / Rotate. Vignetting is corrected first, then distortion and chromatic aberration in one resampling (bicubic); corners that the distortion correction pulls in from outside the picture become transparent, as with the DNG correction. Ports of the lensfun formulas and the unit conversion are documented in `crates/rawgraph-io/src/lensfun/convert.rs`. The database is data under CC BY-SA 3.0 (see the README).

## Dehaze

Add Node → Detail → Dehaze. **Amount** from 0 to 100 removes haze, fog and veiling light (dark channel prior with a guided-filter transmission map); negative values add haze. The node runs on the CPU, so nodes behind it still use the GPU. Its maps are estimated on a reduced grid and all radii scale with the image, so the viewer preview matches the export. Strong values also raise noise and can darken the image; compensate with Exposure behind it.

## Defringe

Add Node → Detail → Defringe. It removes the purple and green colour fringes that appear along high-contrast edges (branches against the sky, window frames, backlit leaves), caused by longitudinal chromatic aberration. Wide-aperture lenses show it most.

- **Purple amount / Green amount** (0 to 20, like Lightroom; default 0 = off). The amount is how far the colour of a fringe pixel is pulled towards grey; 20 removes it completely. Luminance is kept, so edges do not get darker or brighter.
- **Purple / Green hue start and end** (degrees) choose which hues count as a fringe. Defaults are 260 to 320 for purple and 70 to 130 for green. If a fringe is left, widen the range; if real colours next to edges lose colour (a purple flower against the sky), narrow it or lower the amount. A start above the end wraps through 0.
- **Edge radius** (px at full resolution, default 2) is how far from a strong edge the correction reaches. Fringes only change near edges: flat purple or green areas away from edges are not touched. The radius is scaled with the preview size so the viewer matches the export.

Workflow: zoom the viewer to 100 % on a fringed edge, raise Purple amount until the purple line is gone, then Green amount if there is a green line on the other side of the edge. Widen the hue range if a fringe remains, raise Edge radius if the fringe is wider than a few pixels, then lower the amounts to the least that works. Put it before Sharpen so sharpening does not enhance the fringes. The node runs on the CPU, so nodes behind it still use the GPU.

## Colour Range

**Colour Range** (Generators) turns colour ranges of its input into a grayscale intensity map: white where the pixel is selected, black where it is not. Set a Hue centre and width (the band wraps around 360, so centre 0 / width 20 selects 350 to 10), a Saturation range and a Luminance range, each with a Softness that feathers its edge, and optionally Invert. Add an input to an effect's slider (for example Exposure or Filter radius) and wire the Colour Range into it: white applies the full slider value, black leaves the pixel neutral.

The selection reads the stored values, not the displayed picture, so it works on data maps. On a **Normal Map**, colour is the encoded direction (R = X, G = Y, B = Z, 0.5 = zero), so a hue band picks a facing direction and can drive an Exposure intensity for directional relighting. On a **Depth Map** (grey) use the Luminance range, for example to drive Filter radius for a depth blur. Grey pixels have no hue and are only selected when Hue width is 360. Colour Range runs on the CPU as the base of the GPU preview; preview and export use the same evaluation.

## Draw

Draw paints in the viewer. Select it to paint; set Size, Hardness and Flow in Controls and hold Alt to erase. With an image input, Draw inherits the collection and dimensions without copying the source pixels. Unconnected, it uses its own Width and Height and produces one image without needing a photo. Draw starts in Individual mode. To paint a photo-specific control, give Draw the same input as the effect, then wire its output to the added control; a compatible pinned preview lets you paint over downstream Crop / Rotate.

**Paint** chooses what the strokes make:

- **Mask** (default): white strokes on an opaque black canvas, for the intensity inputs of other nodes.
- **Colour**: a full-colour paint layer. Pick the colour with the swatch in the card (shown as on screen; stored in the linear working space) and set **Opacity**; Size, Hardness and Flow shape the stroke, Alt erases paint. Strokes are composited in order with normal "over" blending. Unconnected, the output is a transparent layer at Width x Height (use it as a layer in a Layer node, with any blend mode). With an input, the paint is painted over that picture.
- **Displacement**: a liquify field for the Displace node (see Displace). The **Tool** row picks Push (follows the direction of the stroke), Twirl clockwise or counter-clockwise, Bloat (pushes outwards), Pucker (pulls inwards) and Reconstruct (eases the warp back to nothing under the brush); Alt (Erase) resets the warp completely. Strokes build on each other like in a real liquify tool: a later stroke moves content that earlier strokes already moved. Wire the Draw output into the **Map** input of a Displace node (or use the Liquify group, which does this).

## Displace

Add Node -> Geometry -> **Displace** moves the pixels of its **Image** input by a **Map** input (any size; it is resampled to the picture). Without a map, or with Amount 0, the picture passes through unchanged. Each pixel shows the picture at `x - d(x)`, so a map that points right moves the content right.

- **Mode**: *Offset (RG)*: the map's red channel is the move in x and green the move in y, signed floats (0 = no move, 1 = Amount, -1 = Amount the other way). *Direction (hue)*: the hue of the map colour is the direction (the same hue convention as the Filter node's motion direction: red = right, yellow = right-down, green = down-right to left, y points down) and the brightness is the strength, so a hue-coloured brush can steer pixels; grey does not move anything.
- **Amount**: how far a map value of 1.0 moves the picture, in per mille of the long edge (so previews and exports match); the default is 100 (10 %).
- **Edges**: *Clamp* repeats the border pixels, *Mirror* reflects them, *Transparent* leaves transparent pixels.
- **Interpolation**: *Bilinear* or *Bicubic* (sharper, slower).

Displace runs on the CPU. Crop handles and pickers upstream of it keep working; behind a Displace they are treated like behind Lens Correction.

## Liquify

Add Node -> Effects -> **Liquify (group)** (search *liquify*, *push*, *warp*, *bloat*, *pucker*, *twirl*) inserts a Draw node in Displacement mode feeding a Displace node. Select the group, pick a Tool in the Controls and paint on the picture: each stroke warps the picture, and later strokes build on earlier ones. The group publishes **Amount**, **Edges** and **Interpolation**. Undo steps are per stroke; **Clear all** removes the warp.

## Spot Removal

Add Node → Detail → **Spot Removal** removes sensor dust, skin blemishes and other small marks, like Heal and Clone in Lightroom. Select the node and view it (or a node behind it; Crop / Rotate nodes in between are fine, the circles follow the crop): its spots appear on the picture as circles. A **solid ring** is the spot to repair, the **dashed ring** joined to it by a dotted line is the source the repair is taken from.

- **Add**: click the spot you want gone. The source is found automatically: the node looks on rings around the spot (2.5 to 6 radii away, never overlapping the spot or the edge) for the place whose surroundings and texture match best.
- **Move**: drag the solid ring to move the repair, drag the dashed ring to take the repair from somewhere else.
- **Remove**: right click a ring, or select a spot and press Delete or Backspace. **Clear all spots** in Controls removes every spot of the image.
- **Size, Feather, Opacity**: the bar over the picture and the Controls card hold the same settings. They are the values new spots start with; while a spot is selected they edit that spot. Size is a share of the picture's short side, so a spot keeps its place and size at every zoom and in the export. `[` and `]` make the size smaller or larger.
- **Heal | Clone**: *Heal* keeps the texture of the source and takes colour and brightness from around the spot, so it blends into a gradient such as sky or skin. *Clone* copies the source exactly (use it for hard edges, or when the source should keep its own brightness).

Every change is one undo step; a drag is one step.

**Individual and All**: a new Spot Removal starts in **Individual** mode, so the spots belong to the photo you edit and other photos keep their own (blemishes and one-off dust). Switch the node to **All** when the same spots should repair every photo: sensor dust sits at the same place in every shot of a session, so one set of spots cleans the whole folder. The spots are stored in the node and applied to the picture that enters it, so place the node before Crop / Rotate when the spots should be in the uncropped frame. The overlay works when the viewed picture is this node's own or is reached from it through Crop / Rotate only; behind another geometry node (Lens correction, Stabilize) the viewer says to view the node itself.

A node holds up to 2000 spots per image. The repair runs on the CPU.

## Generator

Controls shows only settings used by the selected type. Solid creates a uniform colour using its colour picker.

**Colour picker.** Colours are chosen with one picker everywhere (Solid colour, gradient colour stops): click the swatch to open it. Drag in the square for saturation and brightness, use the strip for the hue, or type a hex value (`#RRGGBB`), R G B (0 to 255) or H S V. The **Previous** swatch next to the new colour goes back to the colour the picker was opened with. The picker shows and edits display colours from 0 to 1; a stored value outside that range (possible in older graphs and through group parameters) is shown clamped and stays as it is until you change the colour.

**Angle dials.** Gradient angle and the Filter's Direction are dials: drag around the centre to turn. Turning past the end of the range carries on at the other end (past 180° comes -180°, past 360° comes 0°), and so does a typed value (190 becomes -170). Arrow keys turn by 1°, with Shift by 10°; double-click the dial or its label to reset. Radial gradients have independent X/Y scales and an angle; their axes are relative to the short edge, so equal scales are circular in any frame. Drag the two axis handles to resize, the outer handle to rotate, and the centre to move. Ramp smoothness is shown only for smooth interpolation.

Generator uses an optional input's dimensions and collection, or produces a standalone image at the configured dimensions. It offers Gradient, seeded Noise, checker Pattern, Solid and Chart. **Chart** draws a broadcast test chart for checking the viewer, scopes and grades: **SMPTE HD bars (RP 219)**, with 75 % bars between 40 % grey wings, 100 % cyan, blue, yellow and red chips, a black-to-white ramp and the PLUGE row (−2 %, 0, +2 %, 0, +4 % around black), or **EBU 75 % bars** (100 % white, the six colours at 75 %, black). Chart values are display code values like the Display output: with Display they appear 1:1 in the viewer and scopes (75 % bars land on the vectorscope targets); the −2 % PLUGE step is below black and shows as black. Gradient supports Linear, Radial, Angle, Reflected, and Diamond styles, with angle (90° for a vertical gradient), scale, reverse, interpolation, smoothness, and optional dithering. Click in either ramp lane to add a colour or opacity stop, drag it to move it, or select it to edit its value, position, midpoint to the next stop, or delete it. **Output: Display** (default) interprets colours and stops as sRGB display values and inverts the current viewer tone map after interpolation; the default black-to-white ramp therefore reads 0–1023 on display scopes. Changing the view tone re-evaluates Display generators. Values are clamped to 0–1 before inversion; saturated colours outside the view transform's invertible gamut are projected and can change hue. **Data** preserves the generated numeric channel values directly, for normal maps and other data. When feeding a control input, Display behaves as Data so white is 100% control. Export evaluation uses the session view tone as well; preview exposure is excluded from the inverse and from exports. Export tone-map and colour-space settings still affect the final file. Reverse does not move stored stops. Noise is a separate Generator mode.

Preview filenames, the window title, the splash screen, and `--version` use `YYMM.N` (monthly release number, starting at `1`), for example `2611.3`. Cargo stores the same version as SemVer, `26.11.3`.

## Viewer handles

Some nodes can be edited directly on the picture. The handles appear only while that node
is selected, its Controls panel is open and the pointer is over the viewer. The
ordinary viewer can show the node's own result or a downstream result, including a pinned
consumer of a standalone Generator connected to one control input. Handles follow downstream
Crop / Rotate stages. Each Split Viewer pane applies these rules to its own picture and pin;
starting a drag in one pane keeps that pane's mapping until release. Unrelated views, multiple
consumers and unsupported geometry do not provide this control mapping. Brush painting, the crop
frame remain available only in the single viewer. Drag a handle to change the setting live; each drag is one
undo step. Double-click a handle to reset what it controls. In Individual mode a drag changes the photos selected in the gallery
(the photo on screen when only one is selected), and only the setting that moved. Space+drag and the middle button still pan.

- **Generator (Gradient):** Linear shows a line from the start (hollow knob, where the ramp
  begins) to the end (filled knob); drag either end to set angle and length while the other
  end stays put. Radial and Diamond show their outer contour with an edge knob (radius and
  angle); Reflected shows both mirrored ends; Angle shows a direction knob. The small
  hollow centre knob moves the whole gradient (new **Gradient center X / Y** settings,
  default 50 % / 50 %, so older graphs look the same). Double-click the centre to recentre;
  double-click an end to reset angle and scale.
- **Crop / Rotate:** while the node is selected the viewer shows its whole picture, turned and
  rotated, with the parts outside the crop darkened (about 45 %) and the corners the rotation
  leaves empty in the viewer background, so you see what you are cutting away (like Lightroom).
  Drag the corners, edges or the inside of the crop frame; the bar over the picture has the
  aspect menu, portrait / landscape and **Reset**.
  - The node card, top to bottom: **Orientation** (four buttons: upright, 90° clockwise, 180°,
    90° counter-clockwise) with the **Flip horizontal** / **Flip vertical** toggles next to them;
    **Rotate** (−45° to 45°, double-click for 0°) with **Auto** and **Level** under it; **Aspect**
    (the same presets as the bar, written 1:x with the common ratio in brackets: Free, Original,
    1:1, 1:1.5 (3:2), 1:1.33 (4:3), 1:1.78 (16:9), 1:1.25 (4:5)), the portrait / landscape switch
    and **Reset**; then the four crop edges under a small "Crop" heading.
  - The aspect is stored in the node, so it survives reselecting the node and the bar and the card
    always show the same choice. Older projects open with Free.
  - **Auto** levels the picture: it uses the camera's level sensor when the file records the roll
    (Canon, Fujifilm, OM System / Olympus, Panasonic, DJI) and no other geometry node sits before
    the node; otherwise it looks for the strongest near-horizontal or near-vertical lines (within
    20°) in the picture entering the node. One undo step; the status bar says by how much it
    rotated ("Rotated by -1.7° (horizon)") or "No clear horizon found".
  - **Level** arms a line tool (amber while armed): drag along something that should be horizontal
    or vertical; on release the picture is rotated so the line becomes level (the nearer of the
    two). Esc or a second click on **Level** cancels.
- **Vignette:** three rings at the exact distances the effect uses (the same
  centre-to-half-diagonal metric): the bright ring is the midpoint, the faint inner and
  outer rings are where the feather starts and reaches full strength. Drag the midpoint
  knob (top right) or a feather knob (bottom right).
- **Filter (Motion kernel):** an arrow from the image centre points along the blur; the
  faint line through the centre shows the streak length (the radius). Drag the arrow head
  to set Direction, even when a Direction (hue) map is connected. Hidden for other kernels.
- **White balance picker:** the white-balance card of Develop has a **Pick** button (eyedropper icon;
  amber while armed, its hint shows under the card on hover). Then
  click a grey or white area in the viewer (or drag a box over it): RawGraph averages a small patch of the node's
  input (not its output) and sets temperature and tint so that patch becomes neutral.
  Develop switches to Custom white balance. The picker turns itself off after one click;
  Escape cancels. A colour beyond the slider ranges gets the closest setting and a note.
  It works the same from the **Develop group**: with the group selected (the viewer shows the group's
  output) the White Balance section's **Pick** edits the group's White Balance node; with the Develop
  node itself selected, inside or outside a group, nothing changes. When a Lens Correction or Stabilize
  node lies between the White Balance node and the picture shown (the Develop group ends with Lens
  Correction), the patch is read from the node's input rendered through that same geometry, with the
  colour nodes from White Balance on left out, so the box still covers what you clicked. Crop / Rotate
  nodes in between are mapped exactly, as before.

## HDR Merge

The **HDR Merge** node (Collection menu) turns exposure brackets into single scene-linear HDR images. Connect any collection to it; it cuts the collection into image groups and outputs one merged image per group. The merged image has the identity (file, ratings, per-image settings) of the group's reference, the member with the median exposure; the filmstrip marks it with a stack badge showing the number of images. Nodes after the merge work on the merged images like on any others, and export, batch and the viewer need no changes. A group of one image (for example a single shot without capture time) passes through unchanged.

Grouping (`Group by`): **Bracket** (default) starts a new group after a pause longer than `Max gap` (2 s) measured from the end of the previous exposure (start + shutter time, so 1 s / 4 s / 15 s night brackets stay together), at `Max group size` images (9), when a frame repeats an exposure already in the group (within 0.15 stop, so the next bracket of a series starts a new group) or when the exposure value is unknown; a series that spreads over less than 0.7 stop is no bracket and stays single images; **Capture time** uses only gap and size; **Manual** groups the images that share the same non-zero `Group number` (an Individual value, 0 = not grouped); **Whole collection** merges the first `Max group size` images of the input as one group. Images without capture time are never grouped automatically. The exposure value is `log2(shutter x ISO/100 / aperture^2)`; when some image of a group has no f-number the aperture is taken as equal across the group (shutter x ISO decide). The reference is the member with the median exposure value; if a member has no exposure value (Capture time, Manual and Whole collection do not need one) the planned reference is the middle one in capture order, which keeps the identity of the output image, but the merged image is then expressed at the exposure of the frame with the median *measured* brightness.

Merge: every frame gets a white level per colour channel (99.95th percentile of that channel); a channel counts as clipped only where that level is a plateau (more than 0.2 % of the pixels in one histogram bin, well above the bins below), and pixels above `Clip level` of it are clipped. Because the RAW loader neutralises pixels in which one sensor channel clipped (they look grey and moderately bright, not clipped), each brighter frame is also checked against the next darker one: where the darker frame, scaled up by the exposure ratio, predicts a different colour (more than 4 % difference starts dropping the pixel, 12 % drops it, compared on a 3 x 3 mean), the brighter frame's pixel is not trusted. The darkest frame is never cut at its own white level. The exposure ratios between frames are measured from the pixels where both are well exposed (`Exposure ratios` = Measured; frames too far apart for a direct measure are chained through their neighbours in brightness order; then the metadata) or taken from the metadata. With `Align frames` each frame is shifted by whole pixels (median-threshold bitmap search on an image pyramid, up to `Max shift` of the long side; no rotation or sub-pixel alignment) to the reference; a shift is used only when it is clearly better than no shift (mismatch below 0.8 times, at the two finest levels) and does not end on the search limit, otherwise the frame stays unshifted ("alignment unsure"). Samples that a shift moves outside a frame carry no weight. Each pixel is the weighted mean of all frames scaled to the reference exposure: clipped, inconsistent and very dark pixels get no weight, longer exposures count more (less noise); where no frame has weight the darkest (or most consistent) frame is used. `Deghost` drops a frame at pixels where its 3 x 3 mean log luminance disagrees with the reference by more than 1 stop (0) to 0.15 stop (1) after exposure matching, with a 3 x 3 safety border; where the reference itself is clipped or inconsistent the other frames are kept. Alpha is 1; values above 1 are kept. Frames of one group must have the same size (otherwise the node reports it); a group loads all its frames at once, so very large groups need memory for each frame (a 24 MP group of 5 uses about 2.5 GB); in a batch each member is decoded once and its cache entries are dropped as soon as it has been evaluated. The merge polls for cancellation between its stages. The export report counts the non-reference members as "merged into another image" instead of excluded. Limits: translation only (no tripod-free handheld rotation), no tone mapping (use the Develop / Curves nodes), no per-channel black level correction. A 5-frame 24 MP group merges in about 2 s on a 28-thread machine (merge step only, frames already loaded).

## Pixel Sort

Pixel Sort stably sorts all complete RGBA pixels across the image, filling each column top-to-bottom from left to right. Brightness is linear ACEScg luminance; saturation is RGB chroma (max minus min) divided by the largest absolute RGB component, or zero for black; hue is the ACEScg RGB chroma-vector angle (neutral hue zero). These metrics accept signed and HDR values without clamping. Ties retain source row-major order; reverse changes the key direction without reversing ties. Pixels with non-finite RGB sort last in either direction. Alpha travels unchanged with its pixel and does not affect its key.

Preview sorts the available proxy image, so its pattern can differ from the full-resolution export: downsampling and sorting do not commute. This global sort uses memory proportional to the number of pixels.

## LUT

The LUT node (category Colour) applies an Adobe / Resolve `.cube` file. Controls shows the file path with Choose... (native dialog, `.cube` filter), Reload and Clear, plus what loading said (for example "3D 33 - title", or the error with its line number). The path is node data, so Individual mode gives every image its own LUT.

- **Formats:** `LUT_1D_SIZE` (2 to 65536), `LUT_3D_SIZE` (2 to 65, up to 65 - the Adobe spec allows 256), `DOMAIN_MIN` / `DOMAIN_MAX` (the distance must be finite and positive), `TITLE`, `#` comments, keywords in any case, LF, CRLF or CR-only line ends, scientific notation, the Resolve `LUT_1D_INPUT_RANGE` / `LUT_3D_INPUT_RANGE`. A file with both sizes holds the 1D rows first; the 1D table then acts as a shaper before the cube. Hald CLUT images are not supported. A malformed file is an error with the line number, never a panic.
- **Interpolation:** tetrahedral for 3D, linear for 1D, in 32-bit float. Input outside the table domain is clamped to it.
- **Input space:** Display (default) applies the viewer's tone map (without exposure), the LUT, then the inverse view transform, like a Display-mode Generator; colours the view transform cannot reach are clipped by the inverse. sRGB / Rec.709 converts to Rec.709 primaries and the sRGB curve, clamped to 0..1, so highlights above 1 are clipped. ACEScct (log) uses the ACEScct curve on the AP1 primaries. Linear ACEScg feeds the working values to the table. Strength mixes in the working space, `out = in + strength * (LUT result - in)`, so it is continuous even where the space clips (1 % strength moves a highlight by 1 %); at 1 the plain LUT result, at 0 the image passes through bit-identical. NaN input counts as 0 and an infinity as the largest finite value.
- **Caching:** one registry keeps the status of every LUT file (the table or the error, so a broken file is parsed once), up to 64 files and 512 MB, least recently used first. A file is looked at again (size and modification time) at most every 2 s, and the UI never touches the disk: a background thread does the looking and Controls, the status bar and the graph editor show the last known state. The node's fingerprint contains the content of the file, and the render request contains a LUT generation that moves when a file changes, appears or vanishes and when Reload is pressed, so the picture follows an edited file on its own (Reload forces a re-read when an edit keeps size and time stamp).
- **Problems:** a missing or unreadable file is a `Graph::validate()` issue, only for the data in effect (All mode: the file of All; Individual mode: the own file of each image plus the file of All). The viewer passes the image through unchanged. An export does not stop for it: only the items whose LUT cannot be read fail, each with the path and the line of the error, and the other images are written.
- **GPU:** the sRGB, ACEScct and Linear modes run as a tail operation on the GPU (storage buffer, the same tetrahedral code as the CPU; within 1 code value). Display mode needs the inverse view transform, which exists on the CPU only, so that node is the CPU base of the plan: the frame stays on the GPU for the operations after it and the display transform. Export always uses the CPU path.

## Caption sheets and batch rename

**Caption sheet.** A spreadsheet (`.xlsx`, `.xlsm`, `.xls`, `.ods` or `.csv`) maps a photo number to the final
file name: column A = photo number, column B = target name without extension (`076_Anna Berger`), column C = caption.
The columns, the sheet tab and the place of the number in a file name can be changed (default: the last group of digits
of the file name, so `Job-0076.jpg` is photo 76; `first` or a regular expression whose first group is the number are
the alternatives). Rows above the first numeric row (a header) and rows without a number are ignored; the same number in
two rows with different content is reported as ambiguous. The sheet is loaded in Library > Rename files > Caption sheet
and kept for the session (not saved in the project). CSV files may use `;`, `,` or tab, UTF-8 or Latin-1.

**Name tokens.** In the rename template and in the file name template of the Export dialog and of Export nodes:
`{sheet_name}` (column B), `{caption}` (column C), `{no}` / `{no:03}` (the photo number found in the name). An image
without a row in the sheet gets a clear per-image error in the export report ("photo 99 has no row in the caption sheet");
there is no fallback name, and the other images are exported.

**Library > Rename files...** renames files on disk, RAW originals included, for the listed (filtered) images or the selected
image. Rules, applied in this order: name template (`{stem}`, `{counter}` / `{counter:4}` with start, step and digits,
`{date}`, `{time}`, `{datetime}` from the capture time, `{camera}`, the sheet tokens), find/replace (plain or regular
expression, `${1}` for groups), case change, extension case. The counter follows the filmstrip order.

Safety rules (all enforced by the program, each with tests):

- Nothing happens before a full preview (old name -> new name for every file) has no conflict. Conflicts are shown red and
  block the run: two files with the same new name, an existing file that is not part of the rename, an invalid name
  (`< > : " / \ | ? *`, control and text-direction characters), a Windows reserved name (`CON`, `NUL`, `COM0`, `CONIN$`, ...),
  a name ending in a dot or a space, a name longer than 255 characters, a missing source, a photo without a sheet row, a
  file name with more after the photo number (`IMG_1234-2`, `Job-076_v2`, `Smith-346 (1)` are not mapped to their last group of
  digits), files of different name schemes, and a sidecar that belongs to a RAW that is not part of the run. Name comparison
  ignores case on Windows and macOS.
- Warnings in the main window (a sheet rename needs the box "I checked the first and last photo of every block" ticked):
  the folder and the sheet have a different number of photos; sheet numbers have no file, inside or outside the range of
  the folder (a missing head or tail); a block has fewer or more photos than the sheet expects; the number in column B differs
  from column A (a shifted sheet); capture times run backwards against the numbers; files from several folders are mixed;
  paths longer than 259 characters on Windows. The Block check window shows the first and last photo of every block with
  thumbnails.
- The rename is two-phase: every file first gets a unique temporary name in its own folder, then its final name. Chains
  (a -> b, b -> c) and swaps (a <-> b) therefore work. Every single rename is atomic and never replaces: a file that
  appears at a target after the check (a sync client, an export, a second program) makes the rename fail and roll back, it is
  never overwritten (`MoveFileExW` without replace on Windows, `renameat2(RENAME_NOREPLACE)` on Linux, hard link + unlink
  elsewhere). Files are renamed inside their own folder only and never leave the volume.
- The `.xmp` sidecar with the same stem is renamed with its file, but belongs to the RAW when a RAW of that stem exists (if only
  the JPEG is chosen, the entry is blocked instead). `<name>.<ext>.xmp` (darktable), `.pp3` and `.dop` follow their file.
  Optionally files with the same stem (RAW + JPEG) are renamed as one unit.
- Every renamed file that is an image of the open project keeps its image id, content hash, rating, flag, label and edits;
  only its path changes, and the project is marked changed and, when it has a file, saved at once as a revision "Renamed N
  files". If the project cannot follow, the files are renamed back. A project without a file must be saved to keep the new names.
- Afterwards every new file is checked: it exists, has the size it had before (sidecars may change size), the old names are
  gone and no temporary file is left. A failure in either phase, in this check or a cancel puts every file back (best effort;
  whatever could not be put back is listed with its current name).
- The rename runs on its own thread with a progress bar and a Cancel button (cancel = clean rollback). A scan, export or other
  job cannot start meanwhile, and the rename refuses to start while one runs.
- Before the first file is touched the run is written to the undo log, `<project>.rename-log.json` next to the project file (in
  the application data folder `rename\` while the project is not saved), flushed to disk, and again after phase 1 and at the
  end. The log says what state a run was in; "Recover" (window) decides from it and from the disk: a run whose files are all
  at their new names is recorded as done and the project follows, any other is reversed through the temporary names with the
  normal checks (never a direct new -> old rename of a chain). No new rename starts while the log holds an interrupted run.
  A log that is unreadable is reported, not replaced. "Undo last rename" reverses the last finished run the same way; it
  refuses when a file changed or a name is taken, and when none of the log's files is an image of the open project (a log
  of another project).
- Not done: the log is not moved when an unsaved project is saved under a name; Windows paths over the legacy limit are
  warned about, not renamed through the long-path prefix; macOS names are not Unicode-normalised for comparison.

File times and EXIF are not used to verify a rename; the sizes are compared and the block check is looked at.
## Panorama

The **Panorama** node (Collection menu) stitches each sweep of overlapping frames into one wide image. It is an image-group node like HDR Merge (grouping, references, stack badge, merged-into status in the export report all work the same way): connect any collection, it cuts it into groups and outputs one panorama per group. The output has the identity (file, ratings, per-image settings) of the group's reference, the middle frame in capture order (the lower middle for an even count), and the size of the panorama, not of the reference; nodes behind it, the viewer, thumbnails, Layer and Export work on the panorama's own size (a Layer scales a "Crop" layer by the frames' preview-to-file ratio; an Export long-edge limit applies to the panorama; the crop and brush tools do not show their frame behind a Panorama because its size is only known to the render). A group of one image passes through unchanged.

Grouping (`Group by`): **Capture time** (default) starts a new group after a pause longer than `Max gap` (5 s) measured from the end of the previous exposure, or at `Max group size` (25, the most the stitcher takes); **Manual** groups the images that share the same non-zero `Group number` (an Individual value); **Whole collection** stitches the first `Max group size` images as one group. Images without capture time are never grouped automatically.

Settings: `Projection` (Cylindrical, Spherical, Planar), `Blend` (Multiband with `Blend levels` 2 to 6, or Feather), `Match exposure` (exposure gains from the overlaps), `Crop to content` (largest rectangle fully covered), `Feature resolution` (long side of the images the keypoints are found on, 1200 px; the full-resolution pixels are used for the render).

Focal length: `Focal length` = From metadata uses the 35-mm-equivalent focal length of the files (EXIF `FocalLengthIn35mmFilm`, read from the EXIF of JPEG, PNG and TIFF files and from the Exif block of TIFF-based RAW files such as DNG, ARW, NEF; the real `FocalLength` is recorded as well) as pixels = `f35 x diagonal(px) / 43.27 mm` of the first frame as it would be without a crop upstream (the file's full size at the scale of the proxy), which is exact for any sensor shape and unchanged by a Crop before the Panorama. It is not used when one frame lacks the value, when only the real focal length is known (the crop factor is not), or when the frames differ by more than 2 % (a zoom); the stitcher then estimates it and the node reports why. `Focal length (35 mm equiv.)` above 0 replaces both, `Estimate` ignores the metadata. A wrong focal length bends a cylindrical or spherical panorama; a recorded or typed focal length is the start value and the global alignment may move it by up to 10 % (a note appears when it hits that limit). `Keep typed focal length fixed` with a typed value keeps it exactly.

Findings: errors name the files (for example "these images do not overlap the others enough to be stitched: IMG_0412.jpg"), a group that cannot fit the memory budget (frames of 16 bytes per pixel plus the output, up to 70 % of the machine's RAM; the message gives the memory needed and suggests fewer frames or a smaller long edge) is refused after its first frame is loaded and before the others are, and the stitcher's warnings and the focal length notes are shown in the status bar for the viewed image (first one, the rest in the tooltip) and listed per item in the export report; the evaluator keeps them with the cached result (`Evaluator::current_notes`) and its own list (`Evaluator::notes`) is emptied after every request. Members are evaluated one after the other like for HDR Merge (cancellable, each member's cache entries released at once in batch mode), so the memory held is the frames plus the result. The result is cached by the fingerprint of all members and settings; the alignment is not reused between preview sizes, a new size or an export stitches again.

Measured (release profile, 28 threads): five 2560 x 1707 frames (the default preview size, focal length estimated) give a 4556 x 1532 px panorama in about 0.9 s; synthetic cylinder scenes of 480 x 320 px frames reach 50 dB PSNR with the recorded focal length.

## HDR panorama

Chain **Source, HDR Merge, Panorama** (Add node menu, Collection: "HDR panorama (HDR Merge + Panorama)" inserts both connected; connect the Source to the HDR Merge). The HDR Merge turns every bracket into one HDR image at its middle exposure; the Panorama groups those HDR images: it sees each bracket as one capture whose time span runs from the start of its first exposure to the end of its last, so the gap (5 s) is measured from the end of one bracket to the start of the next. The merged HDR frames are stitched in scene-linear light; exposure matching and blending work on values above 1. The filmstrip badge shows the panorama's number of HDR images (tooltip "4 images (12 frames)"); an export reports all frames, brackets included, as merged into the panorama's reference and writes one file per panorama. Tested on four positions x three exposures (EV -2, 0, +2, clipping sensors with the RAW loader's neutralisation of clipped pixels, a window 30 times brighter than the scene): 45.7 dB PSNR against the scene at the reference exposure, window highlights recovered to within 5 %.

Very bright windows or skies have edges a hundred times stronger than any texture; the corner detector therefore keeps candidates down to 10^-7 of the strong corners (1e-3 before), spread over the picture by its per-cell cap, so the texture still produces matches.

## Panorama stitching (maths)

`rawgraph-fx::pano::stitch` joins 2 to 25 overlapping frames (pure Rust; used by the Panorama node). Keypoints are sub-pixel Harris corners (three octaves, bucketed over a grid) with oriented 256-bit descriptors; pair homographies are fitted on full-resolution coordinates (RANSAC, then a robust refinement) and implausible ones (mirrored, scale outside 0.5 to 2, strong perspective) are dropped, which can leave frames unconnected. For the cylindrical and spherical projections all rotations and one shared focal length are refined together over every connected pair, then the horizon is straightened (Brown and Lowe up vector from the camera x axes; it assumes the camera is not rolled differently in each frame). Exposure gains come from the median overlap ratio, ignoring the brightest 1 % of each frame (`exposure_clip` additionally drops samples at or above a level, for clipped display-referred data). Blending is multiband (output clamped at 0) or feathered. Limits: 25 frames, 30,000 px long side, 400 MP, and 4 GiB for the output plus coverage mask (`TooLarge`, also when an allocation fails). NaN or Inf pixels contribute nothing. `Panorama.warnings` reports non-fatal findings such as a focal length at the end of its search range. Measured: planar test scenes reach about 48 dB PSNR (valid area) at 1600 and 3200 px frames; five 6000 x 4000 frames stitch in about 4 s (release).

## Sample photos

Some tests and the examples under `crates/*/examples` work on private sample photos, which are
never part of the repository. Two environment variables point to them:

- `RAWGRAPH_SAMPLES`: folder with the sample photos. Default `%LOCALAPPDATA%\rawgraph\samples`
  (on other systems `$HOME/.local/share/rawgraph/samples`).
- `RAWGRAPH_OUT`: folder for pictures the examples generate. Default `%LOCALAPPDATA%\rawgraph\shots`
  (on other systems `$HOME/.local/share/rawgraph/shots`).

Tests that need sample photos print `skipped: no sample folder (set RAWGRAPH_SAMPLES)` and pass
when the folder does not exist or holds no supported file.

## View transform (ACES 2.0)

The viewer's "ACES 2.0" tone is the ACES 2.0 SDR Output Transform (100 nit, Rec.709 limited), ported from OpenColorIO (`crates/rawgraph-scopes/src/aces2.rs`; the exact port matches OCIO 2.6 within 1e-5). Viewer (CPU and GPU), scopes and display-referred export evaluate one baked 97x97x97 table (`aces2_lut.rs`): input axis ACEScg through ACEScct from 0 to 1024 (8 x r_hit, the clamp of the OCIO built-in), output sRGB-encoded Rec.709, tetrahedral interpolation, clamped to 0..1 after interpolation. Against OCIO the table is within 0.15 % of the code range on the reference set (worst about 1 % at extreme saturated highlights). Generator Display, LUT Display, Chart and Live Capture use a 129^3 inverse table that inverts this forward table (so they read their own code values on screen: neutral ramps within 0.2 of 1023 codes, 75 % bars within half an 8-bit code); its nodes are packed towards black and white, where the transform bends most. Both tables are built once on first use (about 0.4 s on 8 cores). For output spaces wider than Rec.709 the result stays Rec.709-limited and is converted. HDR/PQ output is not implemented.

## Timelapse

Two nodes turn a folder of interval shots into a timelapse sequence. They only prepare the sequence and
the edits; there is no video export yet.

**Source** offers an Order choice: File name (default) or Capture time. **Timelapse** accepts any
image collection and always sorts it by capture time, with missing times last and image IDs breaking ties.
Put the edit nodes (Exposure, White Balance, ...) behind it.

What the Timelapse node does:

- **Exposure compensation.** Each image is multiplied by a linear gain taken from two stored offset
  lists in EV: *Holy Grail* (the camera exposure change from the EXIF shutter, aperture and ISO, relative to
  a reference frame, with optional rotate and stretch) and *Deflicker* (smooths the measured luminance curve
  with a Gaussian of a chosen width in frames and moves every frame onto the smoothed curve; several
  render-measure passes). The offsets are computed by the analysis and stored with the node; each list can
  be switched on and off. Luminance is measured in the reference area (a rectangle, default the whole image)
  as the log2 of the mean linear Rec. 709 luma.
- **Keyframe interpolation.** Switch a node behind the Timelapse node to Individual mode and set values
  on the keyframe images. Every image that is not a keyframe and has no own value for that parameter gets its
  value interpolated between the keyframes in sequence order. Before the first and after the last
  keyframe the value is held. Interpolation is Linear, Hold, Ease, Catmull-Rom or Smooth (monotone cubic, no
  overshoot); *Smoothing* (0..1) rounds off the curve between keyframes and keeps every keyframe exact up to
  0.95. Exposure runs in EV, Temperature in mired (1e6 / K), logarithmic parameters in log, the rest
  linearly; choices and switches hold the previous keyframe's value. Curves and masks are not interpolated.
  Without a Timelapse node nothing is interpolated.

The analysis (camera EV, luminance before and after the edits, deflicker target, Holy Grail proposal,
exposure jumps, gaps in the interval and suggested keyframes) is available to the app through
`rawgraph_engine::timelapse`; the panels for it follow in a later step.
