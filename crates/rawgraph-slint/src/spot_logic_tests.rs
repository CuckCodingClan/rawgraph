use super::*;
use crate::frames::Mapper;
use rawgraph_fx::TransformParams;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn spot(dst: [f32; 2], src: [f32; 2]) -> Spot {
    Settings::default().new_spot(dst, src)
}

fn rect() -> ImageRect {
    ImageRect { x: 10.0, y: 20.0, w: 400.0, h: 200.0 }
}

#[test]
fn settings_make_valid_spots_and_clamp_their_input() {
    let mut s = Settings::default();
    let sp = s.new_spot([0.3, 0.4], [1.7, -2.0]);
    assert!(close2(sp.src, [1.0, 0.0]));
    assert!(close(sp.radius, 0.02) && close(sp.feather, 0.5) && close(sp.opacity, 1.0));
    s.set(1, 500.0);
    s.set(2, -4.0);
    s.set(3, f32::NAN);
    s.set(0, 1.0);
    assert!(close(s.size_pct, SIZE_MAX_PCT) && close(s.feather_pct, 0.0) && close(s.opacity_pct, 0.0));
    assert_eq!(s.mode, SpotMode::Clone);
    let mut g = rawgraph_core::Graph::new();
    let id = g.add_node(rawgraph_core::NodeKind::SpotRemoval, [0.0; 2]);
    let spots = vec![s.new_spot([0.5; 2], [0.2; 2])];
    assert!(g.node_mut(id).unwrap().set_data(rawgraph_core::ImageId(1), Some(rawgraph_core::NodeData::Spots(spots))));
}

#[test]
fn set_field_edits_one_spot_in_place() {
    let mut sp = spot([0.5, 0.5], [0.2, 0.2]);
    set_field(&mut sp, 1, 6.0);
    set_field(&mut sp, 0, 1.0);
    assert!(close(sp.radius, 0.06) && sp.mode == SpotMode::Clone);
    assert!(close2(sp.dst, [0.5, 0.5]) && close(sp.opacity, 1.0));
}

#[test]
fn hit_picks_the_nearest_circle_and_misses_far_away() {
    let spots = [Screen { dst: [100.0, 100.0], src: [200.0, 100.0], r: 20.0 }, Screen { dst: [300.0, 100.0], src: [320.0, 100.0], r: 20.0 }];
    assert_eq!(hit(&spots, [102.0, 98.0]), Some((0, Part::Dst)));
    assert_eq!(hit(&spots, [205.0, 100.0]), Some((0, Part::Src)));
    assert_eq!(hit(&spots, [312.0, 100.0]), Some((1, Part::Src)), "nearer to the second source");
    assert_eq!(hit(&spots, [200.0, 300.0]), None);
    // A tiny circle can still be grabbed.
    let tiny = [Screen { dst: [50.0, 50.0], src: [80.0, 50.0], r: 1.0 }];
    assert_eq!(hit(&tiny, [55.0, 50.0]), Some((0, Part::Dst)));
}

#[test]
fn screen_radius_follows_the_short_side() {
    // Frame 4000 x 2000, picture shown at the same shape: radius 0.05 of the short side = 100 px = 0.025 of the width.
    let s = spot([0.5, 0.5], [0.2, 0.5]);
    let spots = [Spot { radius: 0.05, ..s }];
    let screen = screen_spots(&spots, |p| p, [4000.0, 2000.0], [4000.0, 2000.0], rect());
    assert!(close(screen[0].r, 0.025 * 400.0), "{}", screen[0].r);
    assert!(close2(screen[0].dst, [10.0 + 200.0, 20.0 + 100.0]));
    assert!(screen_spots(&spots, |p| p, [0.0, 2000.0], [1.0, 1.0], rect()).is_empty());
}

#[test]
fn spots_work_behind_a_crop() {
    // A node frame of 400 x 200 px, viewed through a crop of the right half (200 x 200 px).
    let crop = TransformParams { left: 0.5, ..TransformParams::default() };
    let mapper = Mapper::from_stages((400, 200), &[crop]);
    let shown = [200.0, 200.0];
    let view = ImageRect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };
    // A spot at 0.75 / 0.5 of the frame is at the centre of the viewed picture.
    let sp = Spot { radius: 0.1, ..spot([0.75, 0.5], [0.6, 0.5]) };
    let screen = screen_spots(&[sp], |p| mapper.to_viewed(p), [400.0, 200.0], shown, view);
    assert!(close2(screen[0].dst, [100.0, 100.0]), "{:?}", screen[0].dst);
    assert!(close2(screen[0].src, [40.0, 100.0]), "{:?}", screen[0].src);
    // Radius 0.1 of the short side (200 px) = 20 px; the crop keeps the scale.
    assert!((screen[0].r - 20.0).abs() < 0.5, "{}", screen[0].r);
    // A click on the picture maps back to the frame and out to the screen again.
    let click = view.to_frac([100.0, 100.0]).map(|v| mapper.to_consumer(v)).unwrap();
    assert!(close2(click, [0.75, 0.5]), "{click:?}");
    let back = view.to_screen(mapper.to_viewed(click));
    assert!(close2(back, [100.0, 100.0]));
    // A spot in the cropped-away half lands outside the picture.
    let gone = screen_spots(&[spot([0.25, 0.5], [0.3, 0.5])], |p| mapper.to_viewed(p), [400.0, 200.0], shown, view);
    assert!(gone[0].dst[0] < 0.0);
}

#[test]
fn edit_helpers_keep_the_list_consistent() {
    let (a, b, c) = (spot([0.1, 0.1], [0.2, 0.2]), spot([0.3, 0.3], [0.4, 0.4]), spot([0.5, 0.5], [0.6, 0.6]));
    let list = vec![a, b, c];
    let moved = move_part(&list, 1, Part::Dst, [2.0, -1.0]);
    assert!(close2(moved[1].dst, [1.0, 0.0]) && close2(moved[1].src, b.src), "clamped to the picture");
    assert_eq!(move_part(&list, 9, Part::Src, [0.5, 0.5]), list, "an unknown index changes nothing");
    assert_eq!(without(&list, 0), vec![b, c]);
    assert_eq!(without(&list, 7), list);
    let full = vec![a; rawgraph_core::graph::MAX_SPOTS];
    assert!(with_added(&full, b).is_none());
    assert_eq!(with_added(&list, a).map(|v| v.len()), Some(4));
}

#[test]
fn the_selection_follows_removals() {
    assert_eq!(selection_after_remove(Some(2), 2), None);
    assert_eq!(selection_after_remove(Some(3), 1), Some(2));
    assert_eq!(selection_after_remove(Some(0), 1), Some(0));
    assert_eq!(selection_after_remove(None, 1), None);
}

#[test]
fn undo_grouping_a_drag_is_one_change_of_the_list() {
    // The tool writes the live list on every move and commits once on release: the committed history
    // compares only the start and the end of the gesture.
    let base = vec![spot([0.5, 0.5], [0.2, 0.2])];
    let mut live = base.clone();
    for i in 1..=20 {
        live = move_part(&base, 0, Part::Dst, [0.5 + 0.01 * i as f32, 0.5]);
        assert_eq!(live.len(), 1);
    }
    assert_ne!(live, base);
    assert!(close(live[0].dst[0], 0.7));
    // Dragging back to the start is no change at all (no undo step).
    assert_eq!(move_part(&live, 0, Part::Dst, [0.5, 0.5]), base);
}

#[test]
fn the_size_range_is_the_core_range_in_percent() {
    assert!(close(SIZE_MIN_PCT, rawgraph_core::graph::SPOT_RADIUS_MIN * 100.0) && close(SIZE_MAX_PCT, rawgraph_core::graph::SPOT_RADIUS_MAX * 100.0));
}

#[test]
fn clicks_need_little_movement() {
    assert!(is_click([10.0, 10.0], [12.0, 11.0]));
    assert!(!is_click([10.0, 10.0], [20.0, 10.0]));
}

#[test]
fn size_steps_and_count_text() {
    assert!(step_size(2.0, true) > 2.0 && step_size(2.0, false) < 2.0);
    assert!(close(step_size(SIZE_MAX_PCT, true), SIZE_MAX_PCT) && close(step_size(SIZE_MIN_PCT, false), SIZE_MIN_PCT));
    assert_eq!((count_text(0).as_str(), count_text(1).as_str(), count_text(5).as_str()), ("No spots", "1 spot", "5 spots"));
}

#[test]
fn fallback_source_stays_in_the_picture_and_off_the_spot() {
    let a = fallback_source([0.2, 0.5], 0.05, [400.0, 200.0]);
    assert!(a[0] > 0.2 && close(a[1], 0.5));
    let b = fallback_source([0.95, 0.5], 0.05, [400.0, 200.0]);
    assert!(b[0] < 0.95, "no room on the right: the source goes left");
    assert!(fallback_source([0.5, 0.5], 0.05, [0.0, 0.0]).iter().all(|v| (0.0..=1.0).contains(v)));
}

#[test]
fn geometry_has_a_ring_dashes_and_a_line_per_spot() {
    let screen = [Screen { dst: [100.0, 100.0], src: [300.0, 100.0], r: 20.0 }];
    let g = geometry(&screen, [400.0, 200.0], Some(0));
    assert_eq!(g.shapes.len(), 1);
    assert!(g.shapes[0].selected && close(g.shapes[0].r, 0.05) && close2(g.shapes[0].dst, [0.25, 0.5]));
    assert_eq!(g.dashes.len(), 14);
    assert!(!g.line.is_empty() && g.line.iter().all(|p| p[0] > 0.25 && p[0] < 0.75));
    // Touching rings have no line; an empty picture has no geometry.
    let near = [Screen { dst: [100.0, 100.0], src: [110.0, 100.0], r: 20.0 }];
    assert!(geometry(&near, [400.0, 200.0], None).line.is_empty());
    assert_eq!(geometry(&screen, [0.0, 0.0], None), Geometry::default());
}

#[test]
fn only_the_first_spots_and_the_selected_one_get_dashes() {
    let screen = vec![Screen { dst: [10.0, 10.0], src: [60.0, 60.0], r: 5.0 }; 400];
    let plain = geometry(&screen, [100.0, 100.0], None);
    assert_eq!((plain.shapes.len(), plain.dashes.len()), (400, 300 * 14));
    assert_eq!(geometry(&screen, [100.0, 100.0], Some(399)).dashes.len(), 301 * 14);
}
