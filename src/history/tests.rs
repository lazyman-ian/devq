use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

fn policy() -> V {
    json!({"enabled":true,"window":12,"days":30,"min_samples":3,
        "reserve_mib":8192,"cold_mib":4096,"padding_pct":25,
        "swap_burst_mib":128,"swap_hold_seconds":10})
}

fn run(now: f64) -> V {
    json!({"profile":"a".repeat(64),"queued_at":now-500.,"run_ms":2000,"wait_ms":350000,
           "cpu_cores":0.5,"peak_mib":200,"exit_code":0,"partial_tree":false,"lane":"pool",
           "argv":"not-to-be-stored"})
}

#[test]
fn compatible_compact_python_digests() {
    assert_eq!(
        profile_key(
            Path::new("/tmp/abc"),
            &["pnpm".into(), "test".into(), "--foo".into()],
            "other"
        ),
        "57cc6750438df25caa2a80b5355ef72f30d07e31b708d33688dbd9a3e5472eec"
    );
    let args = [
        "python3".into(),
        "👋.py".into(),
        "火".into(),
        "\"\n\t\r\x08\x0c\x0b\x7f".into(),
    ];
    assert_eq!(
        profile_key(Path::new("/tmp/目录/😀"), &args, "other"),
        "d379eb718d0d4e88721c9ecb5c5d00b91918785f47d3c56065543e438deaf9c4"
    );
}

#[test]
fn disabled_and_invalid_policy() {
    for x in [V::Null, json!({})] {
        assert_eq!(history_policy(&x).unwrap(), V::Null);
    }
    let mut cfg = policy();
    assert_eq!(history_policy(&json!({"history":cfg})).unwrap(), cfg);
    for (k, v) in [
        ("min_samples", json!(1)),
        ("cold_mib", json!(0)),
        ("reserve_mib", json!(false)),
        ("window", json!(101)),
        ("enabled", V::Null),
    ] {
        cfg = policy();
        cfg[k] = v;
        assert!(history_policy(&json!({"history":cfg})).is_err(), "{k}");
    }
}

#[test]
fn forecast_handles_cold_start_latest_and_percentile() {
    let cfg = policy();
    assert_eq!(predict(&[], &cfg, None), json!({"samples":0}));
    let mut rows = vec![run(crate::wall()); 12];
    rows[0]["peak_mib"] = json!(8000);
    rows[1]["peak_mib"] = json!(500);
    rows[2]["partial_tree"] = json!(true);
    rows[11]["run_ms"] = json!(3123);
    let forecast = predict(&rows, &cfg, None);
    assert_eq!(
        forecast,
        json!({"samples":12,"complete":11,"peak_mib":500,
                  "cpu_cores":0.5,"seconds":3.123,"padded_mib":625})
    );
    assert_eq!(request_size(&forecast, &cfg), 625);
    assert_eq!(request_size(&predict(&rows[1..4], &cfg, None), &cfg), 4096);
    rows[11]["peak_mib"] = json!(8400);
    assert_eq!(predict(&rows, &cfg, None)["padded_mib"], 10500);
}

#[test]
fn worker_history_needs_evidence_of_spare_capacity() {
    let cfg = policy();
    let cap = |rows: &[V]| worker_cap(rows, &predict(rows, &cfg, None), &cfg);
    assert_eq!(cap(&[]), None);
    let mut rows = vec![run(crate::wall()); 3];
    assert_eq!(cap(&rows), None);
    for row in &mut rows {
        row["workers"] = json!(3);
        row["cpu_cores"] = json!(2.9);
    }
    assert_eq!(cap(&rows), None);
    for row in &mut rows {
        row["cpu_cores"] = json!(1.2);
    }
    assert_eq!(cap(&rows), Some(2));
    let mut saturated = rows[0].clone();
    saturated["workers"] = json!(2);
    rows.push(saturated);
    assert_eq!(cap(&rows), None);
    rows[3]["cpu_cores"] = json!(0.8);
    assert_eq!(cap(&rows), Some(2));
    rows[0]["partial_tree"] = json!(true);
    assert_eq!(cap(&rows), None);
}

#[test]
fn bounded_live_scan_matches_previous_key_at_block_edge_and_ignores_corruption() {
    let temp = tempfile::tempdir().unwrap();
    let paths = [temp.path().join("main"), temp.path().join("other")];
    let now = crate::wall();
    let cfg = policy();
    let mut row = run(now);
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let mut bytes = vec![b'x'; 128 * 1024 - 40];
    bytes.push(b'\n');
    bytes.extend_from_slice(format!("{{\"profile\":\"{a}\",\"broken\":}}\n").as_bytes());
    fs::write(&paths[0], bytes).unwrap();
    for (i, key) in [&a, &b, &"x".repeat(64), &a].into_iter().enumerate() {
        row["profile"] = json!(key);
        row["peak_mib"] = json!(i + 1);
        row["queued_at"] = json!(now - 200. + i as f64);
        row["other"] = json!(b);
        record(&paths, &row);
    }
    record(&paths[1..], &row);
    let Recent { rows, daily, .. } = recent_runs(&paths, &a, &cfg, Some(&b), "f:fixture");
    assert_eq!(daily, 0);
    assert_eq!(
        rows.iter()
            .map(|r| r["peak_mib"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 2, 4]
    );
    for k in [
        "exit_code",
        "signal",
        "run_ms",
        "peak_mib",
        "cpu_cores",
        "partial_tree",
        "queued_at",
    ] {
        let mut invalid = row.clone();
        invalid[k] = json!("invalid");
        assert!(!measured(&invalid, &cfg, now), "{k}");
    }
    let mut too_old = serde_json::to_vec(&row).unwrap();
    too_old.resize(4 * 1024 * 1024 + 2048, b' ');
    too_old.push(b'\n');
    fs::write(&paths[0], too_old).unwrap();
    assert!(recent_runs(&paths[..1], &a, &cfg, None, "f:fixture")
        .rows
        .is_empty());
}

#[test]
fn review_uses_shared_pool_atomic_private_snapshot_and_live_override() {
    use std::io::Write;
    let temp = tempfile::Builder::new()
        .prefix("devq #? 测试")
        .tempdir()
        .unwrap();
    let paths = [temp.path().join("main"), temp.path().join("fallback")];
    let now = crate::wall();
    let cfg = policy();
    let key = "a".repeat(64);
    assert_eq!(
        review_queue(&paths, &V::Null).unwrap(),
        json!({"disabled":true})
    );
    assert!(latest_review(&paths).is_null());
    for i in 0..3 {
        record(&paths[i % 2..], &run(now + i as f64));
    }
    let mut hot = run(now);
    hot["profile"] = json!("c".repeat(64));
    hot["lane"] = json!("light");
    hot["peak_mib"] = json!(1800);
    record(&paths, &hot);
    let mut failed = hot.clone();
    failed["exit_code"] = json!(1);
    failed["initial_lane"] = json!("heavy");
    record(&paths, &failed);
    failed["lane"] = json!("heavy");
    failed["initial_lane"] = json!("light");
    failed["run_ms"] = V::Null;
    record(&paths, &failed);
    let nonfinite = hot
        .to_string()
        .replace("\"cpu_cores\":0.5", "\"cpu_cores\":Infinity");
    writeln!(
        fs::OpenOptions::new().append(true).open(&paths[0]).unwrap(),
        "{nonfinite}"
    )
    .unwrap();
    let report = review::review_at(&paths, &cfg, now).unwrap();
    assert_eq!(report["samples"], 4);
    assert_eq!(report["last_24h"]["pool"]["over_300s"], 7);
    assert_eq!(report["excluded_24h"], 3);
    assert_eq!(latest_review(&paths), report);
    assert_eq!(
        review::review_at(&paths, &cfg, now).unwrap()["already_checked"],
        true
    );
    let db = review::review_path(&paths);
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(memchr::memmem::find(&fs::read(&db).unwrap(), b"not-to-be-stored").is_none());
    for log in &paths {
        fs::write(log, []).unwrap();
    }
    let Recent { rows, daily: n, .. } = recent_runs(&paths, &key, &cfg, None, "f:fixture");
    assert_eq!(n, 3);
    assert_eq!(predict(&rows, &cfg, None)["cpu_cores"], 0.5);
    let mut new = run(now + 490.);
    new["wait_ms"] = json!(0);
    new["cpu_cores"] = json!(2);
    record(&paths, &new);
    assert_eq!(
        predict(
            &recent_runs(&paths, &key, &cfg, None, "f:fixture").rows,
            &cfg,
            None
        )["cpu_cores"],
        2
    );
    assert_eq!(
        review::review_at(&paths, &cfg, now + 86400.).unwrap()["samples"],
        5
    );
    assert_eq!(
        review::review_at(&paths, &cfg, now + 32. * 86400.).unwrap()["profiles"],
        0
    );
    fs::write(db, b"damaged").unwrap();
    assert_eq!(
        recent_runs(&paths, &key, &cfg, None, "f:fixture")
            .rows
            .len(),
        1
    );
}

#[test]
fn inaccessible_primary_falls_back_without_overwriting_a_link() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    fs::write(&target, b"untouched").unwrap();
    let paths = [temp.path().join("main"), temp.path().join("other")];
    symlink(&target, &paths[0]).unwrap();
    record(&paths, &run(crate::wall()));
    assert_eq!(fs::read(target).unwrap(), b"untouched");
    assert_eq!(
        recent_runs(&paths, &"a".repeat(64), &policy(), None, "f:fixture")
            .rows
            .len(),
        1
    );
    assert!(review_queue(&paths, &policy()).is_err());
    assert!(!review::review_path(&paths).exists());
}

#[test]
fn pool_keeps_old_measurements_and_combines_waits() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("one"), dir.path().join("two")];
    let now = crate::wall();
    let cfg = crate::Policy::parse(json!({"adaptive":{"history":{"cold_mib":768}}}))
        .unwrap()
        .cfg;
    let mut r = run(now);
    r["workers"] = json!(3);
    for (index, lane) in ["light", "heavy", "pool"].into_iter().enumerate() {
        r["lane"] = json!(lane);
        r["queued_at"] = json!(now - 500. + index as f64);
        record(&paths, &r);
    }
    let report = review::review_at(&paths, &cfg, now).unwrap();
    assert_eq!(report["last_24h"]["pool"]["count"], 3);
    assert_eq!(report["samples"], 3);
    assert!(report.get("votes").is_none());
    let Recent { rows, daily: n, .. } =
        recent_runs(&paths, &"a".repeat(64), &cfg, None, "f:fixture");
    assert_eq!(n, 3);
    assert_eq!(
        worker_cap(&rows, &predict(&rows, &cfg, None), &cfg),
        Some(1)
    );
    assert_eq!(request_size(&predict(&rows, &cfg, None), &cfg), 250);
    assert_eq!(request_size(&predict(&rows[..2], &cfg, None), &cfg), 768);
}

#[test]
fn fallback_tracks_arguments_without_mixing_projects_or_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let paths = [root.join("log")];
    let cfg = policy();
    let now = crate::wall();
    let args = ["node".into(), "test.js".into(), "a".into()];
    let family = family_key(root, &args, "other", "node-script");
    let mut changed = args.clone();
    changed[2] = "b".into();
    assert_eq!(family, family_key(root, &changed, "other", "node-script"));
    changed[1] = "build.js".into();
    assert_ne!(family, family_key(root, &changed, "other", "node-script"));
    assert_ne!(
        family,
        family_key(Path::new("/"), &args, "other", "node-script")
    );
    let key = "b".repeat(64);
    let fetch = || recent_runs(&paths, &key, &cfg, None, &family);
    for i in 0..3 {
        let mut row = run(now + i as f64);
        row["family"] = json!(family);
        row["peak_mib"] = json!(1600);
        record(&paths, &row);
        assert!(fetch().shared);
        if i < 2 {
            assert_eq!(
                request_size(&predict(&fetch().rows, &cfg, None), &cfg),
                4096
            );
        }
    }
    assert_eq!(
        request_size(&predict(&fetch().rows, &cfg, None), &cfg),
        2000
    );
    review::review_at(&paths, &cfg, now).unwrap();
    fs::write(&paths[0], []).unwrap();
    assert_eq!(fetch().daily, 3);
    assert!(fetch().shared);
    assert_eq!(
        recent_runs(&paths, &key, &cfg, Some(&"c".repeat(64)), &family).daily,
        3
    );
    for i in 0..3 {
        let mut row = run(now + i as f64);
        row["profile"] = json!(key);
        row["family"] = json!(family);
        record(&paths, &row);
    }
    let Recent { rows, shared, .. } = fetch();
    assert!(!shared);
    assert_eq!(predict(&rows, &cfg, None)["peak_mib"], 200);
    let report = review::review_at(&paths, &cfg, now + 86400.).unwrap();
    assert_eq!(report["profiles"], 2);
    assert_eq!(report["samples"], 6);
}

#[test]
fn hook_peak_raises_next_reservation_and_inline_scripts_remain_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let paths = [root.join("log")];
    let cfg = policy();
    let key = |tool, cmd: &str| {
        family_key(
            root,
            &cmd.split_whitespace().map(String::from).collect::<Vec<_>>(),
            "project",
            tool,
        )
    };
    assert_ne!(
        key("python-inline", "python -c a"),
        key("python-inline", "python -c b")
    );
    assert_ne!(
        key("node-script", "env node a"),
        key("node-script", "env node b")
    );
    assert_ne!(key("shell", "sh -c foo 1"), key("shell", "sh -c foo 2"));
    assert_ne!(
        key("package-other", "pnpm run foo a"),
        key("package-other", "pnpm run bar b")
    );
    assert_eq!(key("jest", "jest a"), key("jest", "jest b"));
    let family = key("pre-push", "pre-push origin");
    assert_eq!(family, key("pre-push", "pre-push staging"));
    let mut row = run(crate::wall());
    row["family"] = json!(family);
    row["peak_mib"] = json!(16000);
    row["partial_tree"] = json!(true);
    record(&paths, &row);
    let Recent { rows, shared, .. } = recent_runs(&paths, &"d".repeat(64), &cfg, None, &family);
    assert!(shared);
    assert_eq!(request_size(&predict(&rows, &cfg, None), &cfg), 20000);
}

#[test]
fn a_busy_exact_run_survives_many_small_related_runs() {
    let cfg = policy();
    let now = crate::wall();
    let mut rows: Vec<_> = (0..12).map(|i| run(now + i as f64)).collect();
    let id = "d".repeat(64);
    rows[0]["profile"] = json!(id);
    rows[0]["peak_mib"] = json!(10000);
    rows[0]["cpu_cores"] = json!(5.5);
    assert_eq!(predict(&rows, &cfg, None)["peak_mib"], 200);
    let f = predict(&rows, &cfg, Some(&id));
    assert_eq!(request_size(&f, &cfg), 12500);
    assert_eq!(f["cpu_cores"], 5.5);
}

#[test]
fn compound_profiles_keep_execution_context_and_tool_order() {
    let root = Path::new("/example");
    let shell = |s: &str| {
        family_key(
            root,
            &["bash".into(), "-lc".into(), s.into()],
            "compound",
            "shell",
        )
    };
    let a = shell("cd api && pnpm exec vitest run 'x y.ts' && eslint x.ts");
    assert_eq!(
        a,
        shell("cd api && pnpm exec vitest run z.ts && eslint z.ts")
    );
    for s in [
        "cd web && pnpm exec vitest run z.ts && eslint z.ts",
        "cd api && pnpm exec vitest run z.ts || eslint z.ts",
        "cd api && eslint z.ts && pnpm exec vitest run z.ts",
        "cd api && pnpm exec vitest run --project other z.ts && eslint z.ts",
    ] {
        assert_ne!(a, shell(s));
    }
    for cmd in [
        "node -e 'a()'",
        "echo $HOME",
        "go test a &&",
        "jest 'x",
        "go test x > a",
        "jest a & jest b",
        "unknown file",
    ] {
        assert_ne!(shell(cmd), shell(&format!("{cmd} extra")));
    }
    let wrapped = |s: &str| {
        family_key(
            root,
            &s.split_whitespace().map(String::from).collect::<Vec<_>>(),
            "suite",
            "vitest",
        )
    };
    assert_eq!(
        wrapped("pnpm -C api exec vitest run a"),
        wrapped("pnpm -C api exec vitest run b")
    );
    assert_ne!(
        wrapped("pnpm -C api exec vitest run a"),
        wrapped("pnpm -C web exec vitest run a")
    );
    assert_eq!(
        wrapped("npx -y jest --runTestsByPath a"),
        wrapped("npx -y jest --runTestsByPath b")
    );
}

#[test]
fn historical_cpu_uses_only_unmerged_complete_intervals() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("runs")];
    let cfg = policy();
    let now = crate::wall();
    let mut row = run(now);
    row["tree_samples"] = json!(2);
    row["usage_trace"] = json!([[500, 3000, 100], [1500, 1500, 128]]);
    assert_eq!(trace_floor(&row), Some(1.5));
    record(&paths, &row);
    let fetch = || recent_runs(&paths, &"a".repeat(64), &cfg, None, "f:group").rows;
    assert_eq!(fetch()[0]["cpu_cores"], 1.5);
    review::review_at(&paths, &cfg, now).unwrap();
    assert_eq!(fetch().len(), 1);
    fs::write(&paths[0], []).unwrap();
    assert_eq!(fetch()[0]["cpu_cores"], 1.5);
    row["tree_samples"] = json!(4);
    assert_eq!(trace_floor(&row), None);
    row["tree_samples"] = json!(2);
    row["usage_trace"][1][0] = json!(300);
    assert_eq!(trace_floor(&row), None);
    row["partial_tree"] = json!(true);
    assert_eq!(trace_floor(&row), None);
}

#[test]
fn excess_demand_is_exact_temporary_and_separate_from_successes() {
    let temp = tempfile::tempdir().unwrap();
    let paths = [temp.path().join("log")];
    let cfg = policy();
    let now = crate::wall();
    let key = "a".repeat(64);
    let fetch = || recent_runs(&paths, &key, &cfg, None, "f:fixture");
    let mut row = run(now);
    row["workers"] = json!(1);
    row["cpu_cores"] = json!(3.95);
    row["exit_code"] = json!(1);
    assert_eq!(excess(&row, now + 901.), 0.);
    row["partial_tree"] = json!(true);
    assert_eq!(excess(&row, now), 0.);
    row["partial_tree"] = json!(false);
    record(&paths, &row);
    assert_eq!(fetch().demand, 3.95);
    assert!(fetch().rows.is_empty());
    assert_eq!(
        recent_runs(&paths, &"b".repeat(64), &cfg, None, "f:fixture").demand,
        0.
    );
    let mut success = run(now + 1.);
    success["workers"] = json!(1);
    record(&paths, &success);
    assert_eq!(fetch().demand, 0.);
    success["queued_at"] = json!(now - 490.);
    success["sustained_cores"] = json!(2.5);
    record(&paths, &success);
    assert_eq!(fetch().demand, 2.5);
    assert_eq!(predict(&fetch().rows, &cfg, None)["cpu_cores"], 0.5);
}
