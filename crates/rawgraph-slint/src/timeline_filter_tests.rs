use super::*;
use crate::timeline::{self, ScatterY, Style, ZAxis};
use crate::ui_prefs::ViewOptions;
use rawgraph_core::ImageId;

/// A plain linear (or log) mapping of the plot onto `lo..hi`, for the drag maths without a chart.
struct Lin {
    x: XAxis,
    lo: f64,
    hi: f64,
}

impl AxisMap for Lin {
    fn value(&self, f: f64) -> f64 {
        inv(self.x, tf(self.x, self.lo) + f * (tf(self.x, self.hi) - tf(self.x, self.lo)))
    }
    fn frac(&self, v: f64) -> f64 {
        ((tf(self.x, v) - tf(self.x, self.lo)) / (tf(self.x, self.hi) - tf(self.x, self.lo))).clamp(0.0, 1.0)
    }
    fn extent(&self) -> (f64, f64) {
        (self.lo, self.hi)
    }
}

fn ctx(x: XAxis, step: Option<f64>) -> SnapCtx<'static> {
    SnapCtx { x, step, data: &[] }
}

#[test]
fn every_key_with_a_timeline_axis_maps_to_it_and_the_rest_is_decided() {
    assert_eq!(axis_of(Measure::Iso), Some(XAxis::Iso));
    assert_eq!(axis_of(Measure::ShutterSeconds), Some(XAxis::Shutter));
    assert_eq!(axis_of(Measure::Aperture), Some(XAxis::Aperture));
    assert_eq!(axis_of(Measure::Ev100), Some(XAxis::Ev));
    assert_eq!(axis_of(Measure::CaptureTime), Some(XAxis::Time));
    assert_eq!(axis_of(Measure::Hue), Some(XAxis::Hue));
    assert_eq!(axis_of(Measure::Persons), Some(XAxis::Persons));
    // Every mapped axis has a Number / DateTime / Hue key behind it (a bound is a number or a time).
    for m in Measure::ALL {
        match view_of(m) {
            FilterView::Axis(x) => {
                assert!(matches!(m.kind(), KeyKind::Number | KeyKind::DateTime | KeyKind::Hue), "{m:?}");
                assert_eq!(x == XAxis::Time, m.kind() == KeyKind::DateTime, "{m:?}");
            }
            FilterView::Choices(o) => assert_eq!(m.kind(), KeyKind::Choice(o), "{m:?}"),
            FilterView::Controls => assert!(matches!(m.kind(), KeyKind::Text | KeyKind::TimeOfDay | KeyKind::Number), "{m:?}"),
        }
    }
    // Text keys and keywords stay in the Controls; choice keys get their bars.
    assert_eq!(view_of(Measure::Camera), FilterView::Controls);
    assert_eq!(view_of(Measure::Keyword), FilterView::Controls);
    assert_eq!(view_of(Measure::TimeOfDay), FilterView::Controls);
    assert!(matches!(view_of(Measure::Flag), FilterView::Choices(o) if o.len() == 3));
    // The mapped axis and the core read the same value of a capture.
    let c = CaptureInfo { iso: Some(800.0), shutter_s: Some(0.01), aperture: Some(4.0), captured_unix_ms: Some(1_700_000_000_000), ..CaptureInfo::default() };
    for m in [Measure::Iso, Measure::ShutterSeconds, Measure::Aperture, Measure::Ev100] {
        let a = axis_of(m).unwrap().value(&c).unwrap();
        assert!((a - f64::from(c.measure(m).unwrap())).abs() < 1e-4, "{m:?}");
    }
    assert_eq!(key_value_of(XAxis::Time, XAxis::Time.value(&c).unwrap()), c.key_value(Measure::CaptureTime).unwrap());
}

#[test]
fn range_colours_are_stable_per_index_and_distinct() {
    for (i, colour) in RANGE_COLOURS.iter().enumerate().take(MAX_RANGES) {
        assert_eq!(range_colour(i), *colour);
        assert_ne!(range_colour(i), UNMATCHED_COLOUR, "Unmatched stays grey");
        for j in 0..i {
            assert_ne!(range_colour(i), range_colour(j), "{i} and {j}");
        }
    }
    assert_eq!(range_colour(3), range_colour(3 + RANGE_COLOURS.len()));
    assert_eq!(range_label(1, &NamedRange::default()), "Range 2");
    assert_eq!(range_label(1, &NamedRange::number("High", 0.0, 1.0)), "High");
}

#[test]
fn snapping_uses_real_camera_values_and_nice_steps() {
    // ISO to the next real ISO value, shutter and aperture to third stops.
    assert_eq!(snap(XAxis::Iso, 730.0, None, &[]), 800.0);
    assert_eq!(snap(XAxis::Iso, 110.0, None, &[]), 100.0);
    assert!((snap(XAxis::Shutter, 0.0041, None, &[]) - 1.0 / 250.0).abs() < 1e-9);
    assert_eq!(snap(XAxis::Aperture, 2.7, None, &[]), 2.8);
    // A recorded value right next to the rung wins, so the inclusive test matches it exactly.
    let data = [(1.0f64 / 13.0 + 0.0002).ln()];
    assert_eq!(snap(XAxis::Shutter, 0.077, None, &data), data[0].exp());
    // Time: whole seconds, or whole bin steps.
    assert_eq!(snap(XAxis::Time, 1000.4, None, &[]), 1000.0);
    assert_eq!(snap(XAxis::Time, 1000.4, Some(0.2), &[]), 1000.0, "never below one second");
    assert_eq!(snap(XAxis::Time, 1_000_170.0, Some(300.0), &[]), 1_000_200.0);
    // Value axes: bin steps without float noise; whole numbers for persons; hue stays 0..360.
    assert_eq!(snap(XAxis::Brightness, 0.31, Some(0.1), &[]), 0.3);
    assert_eq!(snap(XAxis::Persons, 2.4, Some(0.25), &[]), 2.0);
    assert_eq!(snap(XAxis::Hue, 362.0, Some(5.0), &[]), 360.0);
    assert_eq!(snap(XAxis::Ev, 11.26, None, &[]), 11.26, "no step: unchanged");
}

#[test]
fn a_drag_on_empty_space_creates_a_snapped_range() {
    let map = Lin { x: XAxis::Brightness, lo: 0.0, hi: 100.0 };
    let b = create_bounds(&map, ctx(XAxis::Brightness, Some(5.0)), 0.62, 0.21);
    assert_eq!((b.lo, b.hi), (Some(20.0), Some(60.0)), "low first, snapped to the bin step");
    // A click (no movement) still gives one step.
    let b = create_bounds(&map, ctx(XAxis::Brightness, Some(5.0)), 0.5, 0.5);
    assert_eq!((b.lo, b.hi), (Some(50.0), Some(55.0)));
    // ISO on its log axis: real values at both ends.
    let iso = Lin { x: XAxis::Iso, lo: 100.0, hi: 6400.0 };
    let b = create_bounds(&iso, ctx(XAxis::Iso, None), iso.frac(700.0), iso.frac(3000.0));
    assert_eq!((b.lo, b.hi), (Some(640.0), Some(3200.0)));
    // Time: seconds, stored inclusive to the millisecond (the end one ms before the axis end).
    let t = Lin { x: XAxis::Time, lo: 1000.0, hi: 2000.0 };
    let b = create_bounds(&t, ctx(XAxis::Time, Some(10.0)), 0.104, 0.5);
    assert_eq!((b.lo, b.hi), (Some(1100.0), Some(1500.0)));
    let rows = edited_table(XAxis::Time, &[], Grab::Create, b).unwrap();
    assert_eq!((rows[0].from, rows[0].to), (Some(1_100_000), Some(1_499_999)));
    assert_eq!(bounds_of(XAxis::Time, &rows[0]), b, "stored and read back exactly");
    // A full table takes no new range.
    let full: Vec<NamedRange> = (0..MAX_RANGES).map(|i| NamedRange::number(format!("R{i}"), 0.0, 1.0)).collect();
    assert_eq!(edited_table(XAxis::Iso, &full, Grab::Create, b), None);
}

#[test]
fn edges_move_one_bound_and_never_pass_the_other() {
    let map = Lin { x: XAxis::Brightness, lo: 0.0, hi: 100.0 };
    let s = ctx(XAxis::Brightness, Some(1.0));
    let b = Bounds { lo: Some(20.0), hi: Some(60.0) };
    assert_eq!(move_edge(&map, s, b, true, 0.333), Bounds { lo: Some(33.0), hi: Some(60.0) });
    assert_eq!(move_edge(&map, s, b, false, 0.8), Bounds { lo: Some(20.0), hi: Some(80.0) });
    assert_eq!(move_edge(&map, s, b, true, 0.9), Bounds { lo: Some(60.0), hi: Some(60.0) }, "stops at the other bound");
    assert_eq!(move_edge(&map, s, b, false, 0.05), Bounds { lo: Some(20.0), hi: Some(20.0) });
    // Log axis: the edge lands on a real ISO value.
    let iso = Lin { x: XAxis::Iso, lo: 100.0, hi: 6400.0 };
    let b = Bounds { lo: Some(400.0), hi: Some(1600.0) };
    assert_eq!(move_edge(&iso, ctx(XAxis::Iso, None), b, false, iso.frac(2400.0)).hi, Some(2500.0));
    // Hue may cross: 300 to 60 wraps through 360.
    let hue = Lin { x: XAxis::Hue, lo: 0.0, hi: 360.0 };
    let b = Bounds { lo: Some(100.0), hi: Some(200.0) };
    assert_eq!(move_edge(&hue, ctx(XAxis::Hue, Some(1.0)), b, true, 300.0 / 360.0).lo, Some(300.0));
    // Time: at least one second wide.
    let t = Lin { x: XAxis::Time, lo: 0.0, hi: 100.0 };
    let b = Bounds { lo: Some(10.0), hi: Some(20.0) };
    assert_eq!(move_edge(&t, ctx(XAxis::Time, None), b, true, 0.5).lo, Some(19.0));
}

#[test]
fn the_body_moves_in_axis_units_and_keeps_its_width_also_on_log_axes() {
    let map = Lin { x: XAxis::Brightness, lo: 0.0, hi: 100.0 };
    let b = move_body(&map, ctx(XAxis::Brightness, Some(1.0)), Bounds { lo: Some(20.0), hi: Some(30.0) }, 0.25, 0.5);
    assert_eq!(b, Bounds { lo: Some(45.0), hi: Some(55.0) });
    // ISO 400..1600 (two stops) moved by one stop is 800..3200.
    let iso = Lin { x: XAxis::Iso, lo: 100.0, hi: 6400.0 };
    let one_stop = 1.0 / 6.0; // six stops across the plot
    let b = move_body(&iso, ctx(XAxis::Iso, None), Bounds { lo: Some(400.0), hi: Some(1600.0) }, 0.3, 0.3 + one_stop);
    assert_eq!(b, Bounds { lo: Some(800.0), hi: Some(3200.0) });
    // Shutter 1/250..1/60 moved two stops slower.
    let sh = Lin { x: XAxis::Shutter, lo: 1.0 / 8000.0, hi: 1.0 / 8000.0 * 2f64.powi(12) };
    let b = move_body(&sh, ctx(XAxis::Shutter, None), Bounds { lo: Some(1.0 / 250.0), hi: Some(1.0 / 60.0) }, 0.1, 0.1 + 2.0 / 12.0);
    assert!((b.lo.unwrap() - 1.0 / 60.0).abs() < 1e-9 && (b.hi.unwrap() - 1.0 / 15.0).abs() < 1e-9, "{b:?}");
    // Aperture f/2.8..f/5.6 moved one stop: f/4..f/8.
    let ap = Lin { x: XAxis::Aperture, lo: 1.0, hi: 16.0 };
    // One stop of light is a factor of sqrt(2) in the f-number: half a doubling, of the four across the plot.
    let stop = 0.5 * 2f64.ln() / 16f64.ln();
    let b = move_body(&ap, ctx(XAxis::Aperture, None), Bounds { lo: Some(2.8), hi: Some(5.6) }, 0.2, 0.2 + stop);
    assert_eq!(b, Bounds { lo: Some(4.0), hi: Some(8.0) });
    // Hue wraps: 340..20 moved by +30 is 10..50.
    let hue = Lin { x: XAxis::Hue, lo: 0.0, hi: 360.0 };
    let b = move_body(&hue, ctx(XAxis::Hue, Some(1.0)), Bounds { lo: Some(340.0), hi: Some(20.0) }, 0.1, 0.1 + 30.0 / 360.0);
    assert_eq!(b, Bounds { lo: Some(10.0), hi: Some(50.0) });
    // An open end stays open.
    let t = Lin { x: XAxis::Time, lo: 0.0, hi: 1000.0 };
    let b = move_body(&t, ctx(XAxis::Time, None), Bounds { lo: Some(100.0), hi: None }, 0.1, 0.3);
    assert_eq!(b, Bounds { lo: Some(300.0), hi: None });
}

fn day(d: i64, h: i64) -> i64 {
    1_700_006_400 + d * 86_400 + h * 3600
}

#[test]
fn time_bands_and_drags_go_through_the_compressed_axis() {
    // Two shoots ten days apart, one image an hour from 10:00 to 16:00 each day.
    let caps: Vec<CaptureInfo> = (0..2)
        .flat_map(|d| (10..=16).map(move |h| CaptureInfo { captured_unix_ms: Some(day(d * 10, h) * 1000), ..CaptureInfo::default() }))
        .collect();
    let items: Vec<(ImageId, &CaptureInfo)> = caps.iter().enumerate().map(|(i, c)| (ImageId(i as u64), c)).collect();
    let tl = timeline::bins_with_step(&items, XAxis::Time, ZAxis::None, 80, None, Some(1800.0));
    let gaps = GapMap::new(&tl, Some(3.0 * 3600.0), 600.0);
    assert_eq!(gaps.gaps.len(), 1, "the ten days collapse into one band");
    let map = PlotMap { tl: &tl, gaps: &gaps };
    // A range over the second shoot sits right of the gap band, the first shoot's left of it (10:00 to 16:00
    // each; the gap starts with the first whole bin after the last image).
    let first = NamedRange { from: Some(day(0, 10) * 1000), to: Some(day(0, 16) * 1000 - 1), ..NamedRange::default() };
    let second = NamedRange { from: Some(day(10, 10) * 1000), to: Some(day(10, 16) * 1000 - 1), ..NamedRange::default() };
    let b = bands(&map, XAxis::Time, &[first.clone(), second]);
    let gap_x0 = gaps.x(gaps.gaps[0].0 as f64);
    let gap_x1 = gaps.x(gaps.gaps[0].1 as f64);
    assert_eq!(b.len(), 2);
    assert!(b[0].x1 <= gap_x0 + 1e-9 && b[1].x0 >= gap_x1 - 1e-9, "{b:?} gap {gap_x0}..{gap_x1}");
    // Both shoots get a similar width although the gap is ten days long.
    assert!(((b[0].x1 - b[0].x0) - (b[1].x1 - b[1].x0)).abs() < 0.05, "{b:?}");
    // Plot fraction and time agree both ways (also next to the gap).
    for v in [day(0, 11) as f64, day(10, 15) as f64] {
        assert!((map.value(map.frac(v)) - v).abs() < 1.0, "{v}");
    }
    // Moving the first shoot's range by its own width (in plot fractions) moves it by real time, not by the
    // ten days a linear axis would give at that spot.
    let s = SnapCtx { x: XAxis::Time, step: bin_step(&tl), data: &tl.times };
    let start = bounds_of(XAxis::Time, &first);
    let moved = move_body(&map, s, start, map.frac(day(0, 11) as f64), map.frac(day(0, 13) as f64));
    assert_eq!(moved.lo, Some(day(0, 12) as f64));
    assert_eq!(moved.hi.unwrap() - moved.lo.unwrap(), start.hi.unwrap() - start.lo.unwrap(), "same width");
    // Creating across the gap gives absolute capture times on both sides.
    let c = create_bounds(&map, s, map.frac(day(0, 15) as f64), map.frac(day(10, 12) as f64));
    assert_eq!((c.lo, c.hi), (Some(day(0, 15) as f64), Some(day(10, 12) as f64)));
}

#[test]
fn hit_testing_prefers_edges_then_the_narrowest_band() {
    let bands = vec![
        Band { range: 0, x0: 0.1, x1: 0.6, lo_edge: true, hi_edge: true },
        Band { range: 1, x0: 0.3, x1: 0.4, lo_edge: true, hi_edge: false },
    ];
    let w = 1000.0;
    assert_eq!(hit(&bands, 0.103, w), Grab::Lo(0));
    assert_eq!(hit(&bands, 0.598, w), Grab::Hi(0));
    assert_eq!(hit(&bands, 0.302, w), Grab::Lo(1));
    assert_eq!(hit(&bands, 0.399, w), Grab::Body(1), "no handle where the bound is outside the view");
    assert_eq!(hit(&bands, 0.35, w), Grab::Body(1), "the narrower band on top wins");
    assert_eq!(hit(&bands, 0.5, w), Grab::Body(0));
    assert_eq!(hit(&bands, 0.8, w), Grab::Create);
    assert_eq!(Grab::Body(1).range(), Some(1));
    assert_eq!(Grab::Create.range(), None);
}

#[test]
fn bands_follow_the_view_open_ends_and_wrapping_hues() {
    let map = Lin { x: XAxis::Iso, lo: 100.0, hi: 6400.0 };
    let rows = vec![NamedRange::number("Low", 50.0, 400.0), NamedRange::number("Off", 12800.0, 25600.0), NamedRange::number("Mid", 800.0, 1600.0)];
    let b = bands(&map, XAxis::Iso, &rows);
    assert_eq!(b.len(), 2, "a range outside the view has no band");
    assert_eq!((b[0].range, b[0].x0, b[0].lo_edge, b[0].hi_edge), (0, 0.0, false, true));
    assert!((b[1].x0 - 0.5).abs() < 1e-9 && (b[1].x1 - 4.0 / 6.0).abs() < 1e-9, "log positions: {b:?}");
    let t = Lin { x: XAxis::Time, lo: 0.0, hi: 100.0 };
    let open = NamedRange { from: Some(50_000), ..NamedRange::default() };
    let b = bands(&t, XAxis::Time, &[open]);
    assert_eq!((b[0].x0, b[0].x1, b[0].hi_edge), (0.5, 1.0, false), "open end runs to the plot edge, no handle");
    let hue = Lin { x: XAxis::Hue, lo: 0.0, hi: 360.0 };
    let b = bands(&hue, XAxis::Hue, &[NamedRange::number("Reds", 330.0, 30.0)]);
    assert_eq!(b.len(), 2, "a wrapping hue range is drawn at both ends");
    assert!(b.iter().all(|x| x.range == 0));
}

#[test]
fn live_counts_follow_the_core_rule_first_range_wins() {
    let rows = vec![NamedRange::number("A", 100.0, 400.0), NamedRange::number("B", 400.0, 1600.0)];
    let vals = [Some(100.0), Some(400.0), Some(800.0), Some(3200.0), None];
    let slots: Vec<Slot> = vals.iter().map(|v| slot_of(&rows, v.map(KeyValue::Num).as_ref(), false, false)).collect();
    assert_eq!(slots, vec![Slot::Range(0), Slot::Range(0), Slot::Range(1), Slot::Unmatched, Slot::Unmatched]);
    assert_eq!(counts(&slots, 2), Counts { ranges: vec![2, 1], unmatched: 2, excluded: 0 });
    let ex = slot_of(&rows, None, false, true);
    assert_eq!(ex, Slot::Excluded);
    // The tinted bars: range keys then Unmatched, excluded images left out.
    let caps: Vec<CaptureInfo> = [100.0f32, 400.0, 800.0, 3200.0].iter().map(|i| CaptureInfo { iso: Some(*i), ..CaptureInfo::default() }).collect();
    let items: Vec<(ImageId, &CaptureInfo)> = caps.iter().enumerate().map(|(i, c)| (ImageId(i as u64), c)).collect();
    let tl = timeline::bins(&items, XAxis::Iso, ZAxis::None, 20);
    let pts: Vec<(f64, Slot)> = caps.iter().zip(&slots).map(|(c, s)| (f64::from(c.iso.unwrap()).ln(), *s)).chain([(6.0, Slot::Excluded)]).collect();
    let tinted = tint_bins(&tl, &pts, &["A".to_owned(), "B".to_owned()]);
    assert_eq!(tinted.z_keys, vec!["A", "B", "Unmatched"]);
    assert_eq!(tinted.z_totals, vec![2, 1, 1]);
    assert_eq!(tinted.bins.iter().map(|b| b.total).sum::<u32>(), 4);
    assert_eq!(timeline::cells(&tinted, Style::Stacked).iter().filter(|c| c.z == 2).count(), 1, "one grey Unmatched cell");
}

#[test]
fn choice_bars_toggle_options_into_the_selected_range() {
    let rows = vec![NamedRange { choices: vec![1], ..NamedRange::default() }];
    let bars = choice_bars(3, &[Some(0), Some(1), Some(1), None], &rows);
    assert_eq!(bars.iter().map(|b| (b.count, b.range)).collect::<Vec<_>>(), vec![(1, None), (2, Some(0)), (0, None)]);
    // Toggle option 2 into range 0, then out again.
    let t = toggle_choice(&rows, Some(0), 2).unwrap();
    assert_eq!(t[0].choices, vec![1, 2]);
    assert_eq!(toggle_choice(&t, Some(0), 2).unwrap()[0].choices, vec![1]);
    // No range selected: a new range of just that option, taken out of any other range.
    let t = toggle_choice(&rows, None, 1).unwrap();
    assert_eq!((t[0].choices.clone(), t[1].choices.clone()), (vec![], vec![1]));
    // Moving an option between ranges.
    let two = vec![NamedRange { choices: vec![0], ..NamedRange::default() }, NamedRange::default()];
    let t = toggle_choice(&two, Some(1), 0).unwrap();
    assert_eq!((t[0].choices.clone(), t[1].choices.clone()), (vec![], vec![0]));
    // Delete and rename.
    assert_eq!(delete_range(&two, 0).unwrap().len(), 1);
    assert_eq!(delete_range(&two, 5), None);
    assert_eq!(rename_range(&two, 1, "  Picks ").unwrap()[1].name, "Picks");
}

#[test]
fn leaving_filter_mode_restores_the_users_options_and_never_changes_them() {
    let user = ViewOptions { timeline: true, scatter: false, tz: ZAxis::Camera, style: Style::Lanes, bin: 3, x: XAxis::Aperture, y: ScatterY::Axis(XAxis::Ev), sz: ZAxis::Lens };
    let mut s = Session::default();
    let f = NodeId(7);
    assert_eq!(s.update(Some(f)), Some(f));
    // A value key: the Scatter view (shown for now) as a histogram of the key; the Timeline view untouched.
    let shown = effective(user, FilterView::Axis(XAxis::Iso));
    assert_eq!((shown.scatter, shown.x, shown.y, shown.sz), (true, XAxis::Iso, ScatterY::Images, ZAxis::None));
    assert_eq!((shown.timeline, shown.tz, shown.style, shown.bin), (true, ZAxis::Camera, Style::Lanes, 3));
    // The capture time: the Timeline view with stacked bars, no breakdown, Auto bins; the Scatter view untouched.
    let shown = effective(ViewOptions { timeline: false, scatter: true, ..user }, FilterView::Axis(XAxis::Time));
    assert_eq!((shown.timeline, shown.tz, shown.style, shown.bin), (true, ZAxis::None, Style::Stacked, 0));
    assert_eq!((shown.scatter, shown.x, shown.y), (true, XAxis::Aperture, ScatterY::Axis(XAxis::Ev)));
    // The X on the chip: normal views with the user's options, and it stays so while the node is selected.
    s.leave();
    assert_eq!(s.active(), None);
    assert_eq!(s.update(Some(f)), None, "a refresh does not bring it back");
    assert_eq!(effective(user, FilterView::Controls), user);
    // Selecting another node and coming back enters filter mode again.
    assert_eq!(s.update(None), None);
    assert_eq!(s.update(Some(f)), Some(f));
    // Another filter directly after a dismissed one: filter mode for the new one.
    s.leave();
    assert_eq!(s.update(Some(NodeId(8))), Some(NodeId(8)));
    // Deselecting: the user's options, untouched.
    assert_eq!(s.update(None), None);
    assert_eq!(chip_text(Measure::Iso), "Metadata Filter: ISO");
}

/// #161: Metadata Filter mode goes to the view that can show the key.
#[test]
fn filter_mode_is_routed_to_the_view_of_its_key() {
    assert_eq!(view_index(view_of(Measure::CaptureTime)), Some(0), "capture time: Timeline view");
    for m in [Measure::Iso, Measure::ShutterSeconds, Measure::Aperture, Measure::Ev100, Measure::Brightness, Measure::Hue, Measure::Persons] {
        assert_eq!(view_index(view_of(m)), Some(1), "{m:?}: Scatter view");
    }
    assert_eq!(view_index(view_of(Measure::Flag)), Some(1), "choice keys: Scatter view (option bars)");
    assert_eq!(view_index(view_of(Measure::Camera)), None, "text keys: Controls only");
    // Every key: time keys to the Timeline view, every other plottable key to the Scatter view.
    for m in Measure::ALL {
        match (view_of(m), view_index(view_of(m))) {
            (FilterView::Axis(XAxis::Time), v) => assert_eq!(v, Some(0)),
            (FilterView::Controls, v) => assert_eq!(v, None),
            (_, v) => assert_eq!(v, Some(1), "{m:?}"),
        }
    }
    // A Choice key keeps the user's X / Y (the option bars replace the chart), but shows the Scatter view.
    let user = ViewOptions::default();
    let shown = effective(user, view_of(Measure::Flag));
    assert!(shown.scatter && shown.x == user.x && shown.y == user.y);
}
