use super::*;

fn sample(run: u32, pass: Pass, format: &str, first: f32, last: f32) -> Sample {
    Sample {
        run,
        pass,
        index: 0,
        file: "a,b.arw".into(),
        format: format.into(),
        camera: "Cam \"X\"".into(),
        file_bytes: 50 << 20,
        proxy: Some((2560, 1707)),
        path: "GPU",
        first_ms: first,
        first_source: "thumbnail",
        final_ms: last,
        eval_ms: 40.0,
        failed: false,
    }
}

#[test]
fn percentile_and_median() {
    let v: Vec<f32> = (1..=20).map(|i| i as f32).collect();
    assert_eq!(percentile(&v, 95.0), 19.0);
    assert_eq!(percentile(&v, 100.0), 20.0);
    assert_eq!(percentile(&v, 0.0), 1.0);
    assert_eq!(median(&v), 10.5);
    assert_eq!(median(&[3.0]), 3.0);
    assert!(median(&[]).is_nan() && percentile(&[], 95.0).is_nan());
    assert_eq!(percentile(&[5.0, 9.0], 95.0), 9.0);
    assert_eq!(sorted(vec![3.0, 1.0, 2.0]), vec![1.0, 2.0, 3.0]);
}

#[test]
fn groups_split_first_pass_repeat_and_cached_and_formats() {
    let mut samples = vec![
        sample(1, Pass::Uncached, "ARW", 100.0, 900.0),
        sample(1, Pass::Uncached, "CR3", 200.0, 1100.0),
        sample(2, Pass::Uncached, "ARW", 50.0, 600.0),
        sample(1, Pass::Cached, "ARW", 10.0, 80.0),
    ];
    let mut bad = sample(1, Pass::Cached, "ARW", 1.0, 99999.0);
    bad.failed = true;
    samples.push(bad);
    let s = summarize(&samples);
    let labels: Vec<(&str, &str, usize)> = s.iter().map(|x| (x.label, x.format.as_str(), x.n)).collect();
    assert_eq!(
        labels,
        vec![
            ("uncached (first pass)", "all", 2),
            ("uncached (first pass)", "ARW", 1),
            ("uncached (first pass)", "CR3", 1),
            ("uncached (repeat)", "all", 1),
            ("cached", "all", 1),
        ]
    );
    assert_eq!(s[0].first_median, 150.0);
    assert_eq!(s[0].final_p95, 1100.0);
    assert_eq!(s[4].failed, 1);
    assert_eq!(s[4].final_median, 80.0);
    assert_eq!(s[0].proxy, "2560x1707");
    assert_eq!(s[0].path, "GPU");
    let t = table(&s);
    assert!(t.contains("uncached (first pass)") && t.lines().count() == 6, "{t}");
}

#[test]
fn an_empty_group_prints_n_a() {
    let mut only_failed = sample(1, Pass::Cached, "ARW", 1.0, 2.0);
    only_failed.failed = true;
    let s = summarize(&[only_failed]);
    assert_eq!((s[0].n, s[0].failed), (0, 1));
    assert!(table(&s).contains("n/a"));
    assert!(summarize(&[]).is_empty());
}

#[test]
fn csv_escapes_and_has_stable_columns() {
    let csv = samples_csv(&[sample(1, Pass::Uncached, "ARW", 12.34, 567.8)]);
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some(SAMPLE_HEADER));
    let row = lines.next().unwrap();
    assert!(row.starts_with("1,uncached,uncached (first pass),0,\"a,b.arw\",ARW,\"Cam \"\"X\"\"\",52428800,2560,1707,GPU,12.3,thumbnail,567.8,40.0,false"), "{row}");
    assert_eq!(SAMPLE_HEADER.split(',').count(), row.matches(',').count(), "one comma inside the quoted file name");
    let sum = summary_csv(&summarize(&[sample(1, Pass::Cached, "ARW", 1.0, 2.0)]));
    assert_eq!(sum.lines().next(), Some(SUMMARY_HEADER));
    assert!(sum.lines().nth(1).unwrap().starts_with("cached,all,1,0,50.00,2560x1707,GPU,1.0,1.0,2.0,2.0"));
    assert_eq!(summary_path(Path::new("C:/x/run.csv")), PathBuf::from("C:/x/run-summary.csv"));
    assert_eq!(csv_field("plain"), "plain");
}
