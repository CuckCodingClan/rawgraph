//! Static UI icons, authored as SVG files in `assets/icons/` and embedded at build time.
//!
//! Each icon is rasterised once per (icon, pixel size) with resvg and kept as an egui texture in
//! the context's data store, so nothing is parsed or rendered per frame. Icons are rendered white
//! (`currentColor` becomes white) and tinted when painted, which gives normal / hover / selected /
//! disabled colours from a single texture.
use egui::{epaint::TextureHandle, Color32, ColorImage, Context, Painter, Pos2, Rect, TextureOptions, Vec2};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Edge of the square icon in points (the SVG `viewBox` is 24 x 24, one unit per point).
pub const ICON_SIZE: f32 = 24.0;

macro_rules! icons {
    ($($variant:ident => $file:literal),+ $(,)?) => {
        /// A static icon. Add a variant here and a file in `assets/icons/` to add an icon.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant),+ }
        impl Icon {
            pub const ALL: &'static [Icon] = &[$(Icon::$variant),+];
            /// The file name stem in `assets/icons/`.
            pub fn name(self) -> &'static str { match self { $(Icon::$variant => $file),+ } }
            /// The embedded SVG source.
            pub fn svg(self) -> &'static str {
                match self { $(Icon::$variant => include_str!(concat!("../../../assets/icons/", $file, ".svg"))),+ }
            }
        }
    };
}

icons! {
    Reset => "reset", Add => "add", Delete => "delete", Pin => "pin", Unpin => "unpin", Gallery => "gallery",
    Scopes => "scopes", Metadata => "metadata", Controls => "controls", Timeline => "timeline",
    SortAscending => "sort-ascending", SortDescending => "sort-descending", Home => "home",
    Settings => "settings", Edit => "edit", Power => "power", Info => "info", Drag => "drag", Input => "input",
    Hide => "hide", Fit => "fit", Reload => "reload", CleanFeed => "clean-feed",
    LayoutSingle => "layout-single", LayoutSideBySide => "layout-side-by-side",
    Layout2x2 => "layout-2x2", LayoutFourStacked => "layout-four-stacked", Layout3x3 => "layout-3x3",
    ChevronDown => "chevron-down", ChevronUp => "chevron-up", ChevronRight => "chevron-right", More => "more", Copy => "copy",
    WbAsShot => "wb-as-shot", WbDaylight => "wb-daylight", WbCloudy => "wb-cloudy", WbShade => "wb-shade",
    WbTungsten => "wb-tungsten", WbFluorescent => "wb-fluorescent", WbFlash => "wb-flash", WbCustom => "wb-custom",
    Minimize => "minimize", Maximize => "maximize", Restore => "restore", Close => "close",
}

/// Rasterise an icon to a `px` x `px` white, premultiplied image. Errors mean a broken SVG file.
pub fn render(icon: Icon, px: u32) -> Result<ColorImage, String> {
    let px = px.max(1);
    let source = icon.svg().replace("currentColor", "#ffffff");
    let tree = resvg::usvg::Tree::from_str(&source, &resvg::usvg::Options::default()).map_err(|e| format!("{}.svg: {e}", icon.name()))?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px).ok_or("empty pixmap")?;
    let scale = px as f32 / tree.size().width().max(1.0);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Ok(ColorImage::from_rgba_premultiplied([px as usize, px as usize], pixmap.data()))
}

type Cache = Arc<Mutex<HashMap<(Icon, u32), TextureHandle>>>;

/// The cached texture of `icon` for the context's current pixels-per-point (rendered on first use).
pub fn texture(ctx: &Context, icon: Icon) -> Option<TextureHandle> {
    texture_px(ctx, icon, (ICON_SIZE * ctx.pixels_per_point()).round().max(1.0) as u32)
}

/// The cached texture of `icon` rasterised at `px` x `px` pixels.
pub fn texture_px(ctx: &Context, icon: Icon, px: u32) -> Option<TextureHandle> {
    let cache: Cache = ctx.data_mut(|d| d.get_temp_mut_or_insert_with::<Cache>(egui::Id::NULL.with("rawgraph-icon-cache"), Default::default).clone());
    let mut map = cache.lock().ok()?;
    if let Some(t) = map.get(&(icon, px)) {
        return Some(t.clone());
    }
    let image = render(icon, px).ok()?;
    let handle = ctx.load_texture(format!("icon-{}-{px}", icon.name()), image, TextureOptions::LINEAR);
    map.insert((icon, px), handle.clone());
    Some(handle)
}

/// Paint `icon` centred on `center` (24 x 24 points), multiplied by `tint`.
pub fn paint(painter: &Painter, icon: Icon, center: Pos2, tint: Color32) {
    if let Some(t) = texture(painter.ctx(), icon) {
        let rect = Rect::from_center_size(center, Vec2::splat(ICON_SIZE));
        painter.image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_has_a_parsing_svg_that_renders_at_1x_and_2x() {
        let mut names = std::collections::HashSet::new();
        for &icon in Icon::ALL {
            assert!(names.insert(icon.name()), "duplicate name {}", icon.name());
            for px in [24, 48] {
                let img = render(icon, px).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(img.size, [px as usize; 2]);
                let lit = img.pixels.iter().filter(|p| p.a() > 0).count();
                assert!(lit > 10, "{} at {px}px is empty", icon.name());
            }
        }
    }

    #[test]
    fn every_svg_file_is_registered_and_uses_the_tintable_24_grid() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icons");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "svg") {
                let stem = path.file_stem().unwrap().to_str().unwrap();
                assert!(Icon::ALL.iter().any(|i| i.name() == stem), "{stem}.svg is not in the icons! list");
            }
        }
        for &icon in Icon::ALL {
            assert!(icon.svg().contains("viewBox=\"0 0 24 24\""), "{}", icon.name());
            assert!(icon.svg().contains("currentColor"), "{}", icon.name());
        }
    }

    #[test]
    fn textures_are_cached_per_size() {
        let ctx = Context::default();
        let a = texture_px(&ctx, Icon::Home, 24).unwrap();
        assert_eq!(texture(&ctx, Icon::Home).unwrap().id(), a.id(), "1x is the 24 px texture");
        assert_eq!(texture_px(&ctx, Icon::Home, 24).unwrap().id(), a.id());
        let b = texture_px(&ctx, Icon::Home, 48).unwrap();
        assert_ne!(b.id(), a.id());
        assert_eq!(b.size(), [48, 48]);
        assert_ne!(texture_px(&ctx, Icon::Reset, 24).unwrap().id(), a.id());
    }
}
