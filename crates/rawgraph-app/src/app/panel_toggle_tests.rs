//! The top-right panel toggles: a click flips the layout flag, and the panel gives its space back.

use super::*;

fn headless_app(dir: &std::path::Path) -> App {
    let ctx = egui::Context::default();
    App::new(&eframe::CreationContext::_new_kittest(ctx), Cli { demo: true, data_dir: Some(dir.to_owned()), ..Default::default() })
}

fn toggle_id(label: &str) -> egui::Id {
    crate::icons::toggle_id(label)
}

/// One frame: the menu bar, the side panels, and the width that is left for the viewer.
fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) -> f32 {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0))),
        events,
        ..Default::default()
    };
    let mut cmds = Vec::new();
    let mut central = 0.0;
    ctx.run_ui(raw, |ui| {
        egui::Panel::top("menu").show(ui, |ui| app.menu_bar(ui, &mut cmds));
        app.filmstrip_panel(ui, 0);
        app.right_column(ui, 0, 400.0);
        egui::CentralPanel::default().show(ui, |ui| central = ui.available_width());
    }).drop_without_applying_deltas();
    for cmd in cmds {
        app.run(cmd, ctx);
    }
    central
}

fn click(ctx: &egui::Context, app: &mut App, label: &str) {
    let rect = ctx.read_response(toggle_id(label)).unwrap_or_else(|| panic!("no {label} toggle")).rect;
    let pos = rect.center();
    let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    frame(ctx, app, vec![egui::Event::PointerMoved(pos)]);
    frame(ctx, app, vec![button(true)]);
    frame(ctx, app, vec![button(false)]);
    frame(ctx, app, vec![]);
}

fn toggle_rects(ctx: &egui::Context) -> Vec<egui::Rect> {
    ["Gallery", "Scopes", "Metadata", "Controls"].map(|l| ctx.read_response(toggle_id(l)).unwrap().rect).to_vec()
}

#[test]
fn toggles_flip_layout_flags_and_give_space_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = headless_app(dir.path());
    let ctx = egui::Context::default();
    app.scopes_pos = ScopesPos::Hidden;
    for _ in 0..3 {
        frame(&ctx, &mut app, vec![]);
    }
    let rects = toggle_rects(&ctx);
    let both = frame(&ctx, &mut app, vec![]);

    // Gallery
    assert!(app.ws.layout.show_filmstrip);
    click(&ctx, &mut app, "Gallery");
    assert!(!app.ws.layout.show_filmstrip);
    let wider = frame(&ctx, &mut app, vec![]);
    assert!(wider > both + 100.0, "the closed gallery gives its width back ({wider} vs {both})");
    click(&ctx, &mut app, "Gallery");
    assert!(app.ws.layout.show_filmstrip);
    assert!((frame(&ctx, &mut app, vec![]) - both).abs() < 1.0);

    // Controls
    assert!(app.ws.layout.show_inspector);
    click(&ctx, &mut app, "Controls");
    assert!(!app.ws.layout.show_inspector);
    let wider = frame(&ctx, &mut app, vec![]);
    assert!(wider > both + 100.0, "the closed controls give their width back ({wider} vs {both})");
    click(&ctx, &mut app, "Controls");
    assert!(app.ws.layout.show_inspector);

    // Metadata docks a panel in the right column and closes again; with Controls hidden it is the column.
    assert!(!app.ws.layout.show_metadata);
    click(&ctx, &mut app, "Controls");
    let none = frame(&ctx, &mut app, vec![]);
    click(&ctx, &mut app, "Metadata");
    assert!(app.ws.layout.show_metadata);
    assert!(none - frame(&ctx, &mut app, vec![]) > 100.0, "the Metadata panel takes a column");
    click(&ctx, &mut app, "Metadata");
    assert!(!app.ws.layout.show_metadata);
    assert!((frame(&ctx, &mut app, vec![]) - none).abs() < 1.0);
    click(&ctx, &mut app, "Controls");

    // The toolbar did not move while panels came and went.
    assert_eq!(toggle_rects(&ctx), rects);
    app.shutdown();
}

#[test]
fn scopes_toggle_restores_the_previous_placement() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = headless_app(dir.path());
    let ctx = egui::Context::default();
    app.ws.layout.show_inspector = false;
    for pos in [ScopesPos::RightColumn, ScopesPos::BottomRight] {
        app.set_scopes_pos(pos);
        for _ in 0..3 {
            frame(&ctx, &mut app, vec![]);
        }
        let open = frame(&ctx, &mut app, vec![]);
        click(&ctx, &mut app, "Scopes");
        assert_eq!(app.scopes_pos, ScopesPos::Hidden);
        let closed = frame(&ctx, &mut app, vec![]);
        if pos == ScopesPos::RightColumn {
            assert!(closed > open + 100.0, "hidden scopes give the column back");
        }
        click(&ctx, &mut app, "Scopes");
        assert_eq!(app.scopes_pos, pos, "toggling on restores the previous placement");
        assert!((frame(&ctx, &mut app, vec![]) - open).abs() < 1.0);
    }
    // The View menu's Hidden entry is remembered the same way.
    app.set_scopes_pos(ScopesPos::RightColumn);
    app.set_scopes_pos(ScopesPos::Hidden);
    app.run(Command::TogglePanel(PanelToggle::Scopes), &ctx);
    assert_eq!(app.scopes_pos, ScopesPos::RightColumn);
    app.shutdown();
}

#[test]
fn metadata_resize_survives_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    let mut app = headless_app(dir.path());
    app.session = crate::session::Session::new(crate::session::tests::png_project(photos.path(), 2), crate::session::tests::provider());
    app.ws.layout.show_metadata = true;
    app.ws.layout.show_inspector = true;
    app.ws.reset_panels = false;
    app.scopes_pos = ScopesPos::Hidden;
    let ctx = egui::Context::default();
    for _ in 0..3 { frame(&ctx, &mut app, vec![]); }
    let rect = |ctx: &egui::Context| -> egui::Rect { ctx.data(|d| d.get_temp(egui::Id::unique("test-metadata-rect"))).unwrap() };
    let initial = rect(&ctx);
    assert!(initial.height() > 300.0, "initial: {initial:?}");
    let start = egui::pos2(initial.center().x, initial.top());
    let end = start + egui::vec2(0.0, -100.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    frame(&ctx, &mut app, vec![egui::Event::PointerMoved(start)]);
    frame(&ctx, &mut app, vec![button(start, true)]);
    frame(&ctx, &mut app, vec![egui::Event::PointerMoved(end)]);
    frame(&ctx, &mut app, vec![button(end, false)]);
    frame(&ctx, &mut app, vec![]);
    let resized = rect(&ctx).height();
    assert!(resized > initial.height() + 50.0, "initial {initial:?}, resized {resized}");
    app.session.select_index(1);
    for _ in 0..4 { frame(&ctx, &mut app, vec![]); }
    assert!((rect(&ctx).height() - resized).abs() < 1.0, "resized {resized}, after {:?}", rect(&ctx));
    app.shutdown();
}

#[test]
fn panel_flags_survive_a_saved_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = headless_app(dir.path());
    let ctx = egui::Context::default();
    app.run(Command::TogglePanel(PanelToggle::Metadata), &ctx);
    app.run(Command::TogglePanel(PanelToggle::Gallery), &ctx);
    app.run(Command::TogglePanel(PanelToggle::Controls), &ctx);
    let spec = app.current_spec();
    assert!(spec.layout.show_metadata && !spec.layout.show_filmstrip && !spec.layout.show_inspector);
    let json = serde_json::to_string(&spec).unwrap();
    let back: crate::workspace::WorkspaceSpec = serde_json::from_str(&json).unwrap();
    app.ws.layout = MainLayout::default();
    app.apply_spec(&back);
    assert!(app.ws.layout.show_metadata && !app.ws.layout.show_filmstrip && !app.ws.layout.show_inspector);
    // A workspace saved before the Metadata panel existed opens with it closed.
    let old = json.replace("\"show_metadata\":true,", "");
    assert!(!old.contains("show_metadata"));
    let old: crate::workspace::WorkspaceSpec = serde_json::from_str(&old).unwrap();
    assert!(!old.layout.show_metadata);
    app.shutdown();
}

#[test]
fn gallery_icon_controls_work_at_narrow_and_wide_widths() {
    for width in [170.0, 420.0] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = headless_app(dir.path());
        app.ws.layout.filmstrip_w = width;
        app.session.filter.text = "example".to_owned();
        let ctx = egui::Context::default();
        for _ in 0..3 { frame(&ctx, &mut app, vec![]); }
        let icon = |label: &str| ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique(("test-icon", label))).unwrap());
        let click_at = |app: &mut App, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(&ctx, app, vec![egui::Event::PointerMoved(pos)]);
            frame(&ctx, app, vec![button(true)]);
            frame(&ctx, app, vec![button(false)]);
        };
        let direction = icon("Ascending sort; switch to descending");
        let clear = icon("Clear filters");
        assert!(direction.right() <= width && clear.right() <= width, "icons clip at {width}: {direction:?} {clear:?}");
        click_at(&mut app, direction.center());
        assert!(app.session.filter.descending);
        click_at(&mut app, clear.center());
        assert!(app.session.filter.text.is_empty());
        assert!(app.session.filter.descending, "clearing filters must preserve sort direction");
        app.shutdown();
    }
}
