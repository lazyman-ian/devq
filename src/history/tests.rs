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
        ("short_cpu_trial", json!("true")),
    ] {
        cfg = policy();
        cfg[k] = v;
        assert!(history_policy(&json!({"history":cfg})).is_err(), "{k}");
    }
}

#[test]
fn short_jobs_need_repeated_evidence_for_the_smaller_cpu_budget() {
    let key = "a".repeat(64);
    let mut row = run(crate::wall());
    row["cpu_cores"] = json!(5.3);
    row["sustained_cores"] = json!(5.8);
    row["workers"] = json!(6);
    let mut rows = vec![row; 6];
    rows[0]["cpu_cores"] = json!(6.6);
    rows[0]["sustained_cores"] = json!(7.1);
    let forecast = predict(&rows, &policy(), None);
    let target = |r: &[V], f: &V| short_cpu_target(r, &key, f, 3, 0.);
    assert_eq!(target(&rows, &forecast), Some(6));
    let mut full = [rows.clone(), rows.clone()].concat();
    let full_forecast = predict(&full, &policy(), None);
    assert_eq!(full_forecast["cpu_cores"], 6.6);
    assert_eq!(target(&full, &full_forecast), Some(6));
    full[1]["sustained_cores"] = json!(6.1);
    assert_eq!(target(&full, &full_forecast), None);
    assert_eq!(target(&rows[..5], &forecast), None);
    assert_eq!(short_cpu_target(&rows, &key, &forecast, 7, 0.), None);
    assert_eq!(
        short_cpu_target(&rows, &key, &forecast, 3, crate::wall()),
        None
    );
    for (k, value) in [
        ("profile", json!("other")),
        ("partial_tree", json!(true)),
        ("run_ms", json!(4001)),
        ("run_ms", json!(999)),
        ("sustained_cores", V::Null),
        ("sustained_cores", json!(6.1)),
        ("exit_code", json!(1)),
        ("workers", json!(0)),
    ] {
        let mut changed = rows.clone();
        changed[1][k] = value;
        assert_eq!(target(&changed, &forecast), None, "{k}");
    }
    for k in [
        "retry_cores",
        "scaled_workers",
        "demand_cores",
        "native_parallelism",
    ] {
        let mut changed = forecast.clone();
        changed[k] = json!(true);
        assert_eq!(target(&rows, &changed), None, "{k}");
    }
    rows.swap(0, 4);
    assert_eq!(target(&rows, &forecast), None);
    // Recent mean consumption can mask a sustained burst beyond the worker cap.
    for (row, (workers, sustained)) in
        rows.iter_mut()
            .zip([(6, 10.9), (6, 5.7), (5, 5.7), (2, 6.5), (5, 7.4), (6, 1.0)])
    {
        row["workers"] = json!(workers);
        row["sustained_cores"] = json!(sustained);
    }
    let mut native = forecast;
    refine(&mut native, &rows, &key, "other", &policy());
    assert_eq!(native["native_parallelism"], true);
    assert_eq!(target(&rows, &native), None);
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
    let hour = recent(&paths, now);
    assert_eq!(hour["started"]["count"], 1);
    assert_eq!(hour["limited"], false);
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

#[test]
fn stable_short_runs_reduce_startup_cost_without_hiding_saturation() {
    let cfg = policy();
    let key = "a".repeat(64);
    let mut r = run(1000.);
    r["workers"] = json!(4);
    let mut b = run(1001.);
    b["workers"] = json!(3);
    let plan = |rows: &[V]| {
        let mut f = predict(rows, &cfg, Some(&key));
        refine(&mut f, rows, &key, "other", &cfg);
        (request_size(&f, &cfg), worker_cap(rows, &f, &cfg))
    };
    assert_eq!(plan(&[r.clone(), b.clone()]), (1024, Some(1)));
    b["workers"] = json!(1);
    assert_eq!(plan(&[r.clone(), b.clone()]), (1024, None));
    b["profile"] = json!("b".repeat(64));
    b["workers"] = json!(4);
    assert_eq!(plan(&[r.clone(), b.clone()]), (2048, None));
    for (name, value) in [
        ("peak_mib", json!(1500)),
        ("partial_tree", json!(true)),
        ("run_ms", json!(5100)),
        ("exit_code", json!(1)),
        ("cpu_cores", json!(2.1)),
    ] {
        let mut other = b.clone();
        other[name] = value;
        assert_eq!(plan(&[r.clone(), other]), (4096, None));
    }
}

#[test]
fn only_exact_unmerged_complete_intervals_can_protect_a_phase() {
    let cfg = policy();
    let key = "a".repeat(64);
    let mut r = run(1000.);
    r["usage_trace"] = json!([[500, 200, 100], [1500, 3125, 200]]);
    r["tree_samples"] = json!(2);
    let phases = |r: V| {
        let rows = [r];
        let mut f = predict(&rows, &cfg, None);
        refine(&mut f, &rows, &key, "compound", &cfg);
        f["phases"].clone()
    };
    assert_eq!(phases(r.clone()), json!([[500, 1500, 13]]));
    for (name, value) in [
        ("profile", json!("other")),
        ("tree_samples", json!(40)),
        ("partial_tree", json!(true)),
        ("run_ms", json!(1000)),
    ] {
        let mut other = r.clone();
        other[name] = value;
        assert!(phases(other).is_null());
    }
}

#[test]
fn cold_prior_is_scoped_bounded_and_survives_daily_compaction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = [dir.path().join("timings.jsonl")];
    let cfg = policy();
    let now = crate::wall();
    let digest = |path: &str, args: &[&str]| {
        scope_key(
            Path::new(path),
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "suite",
            "jest",
        )
    };
    let scope = digest("/a", &["pnpm", "exec", "jest", "--config=a"]).unwrap();
    assert_eq!(digest("/a", &["jest", "--config=b"]), Some(scope.clone()));
    assert_ne!(digest("/b", &["jest"]), Some(scope.clone()));
    assert!(digest("/a", &["jest", "--cwd", "elsewhere"]).is_none());
    assert!(digest("/a", &["bash", "-c", "opaque"]).is_none());
    let key = "d".repeat(64);
    let fetch = || scoped_runs(&paths, &key, &cfg, None, "f:new", Some(&scope));
    let mut f = json!({"samples":0});
    for i in 0..3 {
        let mut r = run(now + i as f64);
        r["profile"] = json!(format!("{i:064x}"));
        r["scope_key"] = json!(scope);
        record(&paths, &r);
    }
    assert!(fetch().rows.is_empty());
    assert!(cold_start(&mut f, &fetch().prior, &cfg));
    assert_eq!(request_size(&f, &cfg), 1024);
    assert_eq!(f["samples"], 0);
    review::review_at(&paths, &cfg, now)?;
    fs::write(&paths[0], [])?;
    let mut prior = fetch().prior;
    assert_eq!(prior.len(), 3);
    prior[0]["peak_mib"] = json!(12008);
    assert!(cold_start(&mut f, &prior, &cfg));
    assert_eq!(request_size(&f, &cfg), 8192);
    prior[0]["partial_tree"] = json!(true);
    assert!(!cold_start(&mut f, &prior, &cfg));
    Ok(())
}

#[test]
fn merged_nested_phases_require_boundary_counters_and_ignore_peaks() {
    let mut r = run(1000.);
    r["tree_samples"] = json!(40);
    r["usage_trace"] = json!([[1000, 12000, 200], [2000, 13000, 300]]);
    r["trace_cpu_ms"] = json!([200, 3200]);
    let mut f = json!({"cpu_cores":1.6});
    refine(
        &mut f,
        &[r.clone()],
        &"a".repeat(64),
        "nested-suite",
        &policy(),
    );
    assert_eq!(f["phases"], json!([[1000, 2000, 12]]));
    r["trace_cpu_ms"] = json!([200, 100]);
    assert!(intervals(&r).is_none());
}

#[test]
fn worker_response_distinguishes_scaling_and_native_threads() {
    let key = "a".repeat(64);
    let plan = |rates: [f64; 3]| {
        let mut rows = Vec::new();
        for (n, rate) in [1, 5, 5].into_iter().zip(rates) {
            let mut row = run(1000.);
            row["workers"] = json!(n);
            row["cpu_cores"] = json!(rate);
            rows.push(row);
        }
        let mut f = predict(&rows, &policy(), None);
        refine(&mut f, &rows, &key, "suite", &policy());
        f
    };
    let flat = plan([12.2, 12.54, 11.56]);
    assert_eq!(flat["observed_worker_limit"], 1);
    assert_eq!(
        crate::scheduler::Forecast::new(&flat, None).startup_range(),
        (13, 13)
    );
    let elastic = plan([0.9, 4.7, 4.8]);
    assert_eq!(elastic["scaled_workers"], 1);
    assert_eq!(
        crate::scheduler::Forecast::new(&elastic, None).startup_range(),
        (5, 1)
    );
}

#[test]
fn worktrees_share_only_matching_operations_and_use_bounded_priors() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let now = crate::wall();
    let cfg = policy();
    let paths = vec![root.join("jobs")];
    let main = root.join("main");
    let other = root.join("other");
    fs::create_dir_all(main.join(".git/worktrees/other"))?;
    fs::create_dir_all(other.join("app"))?;
    fs::create_dir_all(main.join("app"))?;
    fs::write(other.join(".git"), "gitdir: ../main/.git/worktrees/other\n")?;
    let keys = |dir: &Path, op: &str| {
        related_keys(
            dir,
            &["go".into(), op.into(), "./...".into()],
            "project",
            "go",
        )
    };
    let a = keys(&main.join("app"), "test");
    let b = keys(&other.join("app"), "test");
    assert!(a["repo_key"].is_string());
    assert_eq!(a, b);
    assert_ne!(a["repo_key"], keys(&other, "test")["repo_key"]);
    assert_ne!(a["tool_key"], keys(&other, "build")["tool_key"]);
    assert_ne!(a["repo_key"], keys(&other.join("app"), "build")["repo_key"]);
    let score = |keys: &V| {
        let mut f = json!({"samples":0});
        fallback(&paths, &cfg, keys, "go", "project", &mut f);
        f
    };
    for i in 0..5 {
        let mut r = run(now + i as f64);
        r["profile"] = json!(format!("{i:064x}"));
        r["repo_key"] = a["repo_key"].clone();
        r["tool_key"] = a["tool_key"].clone();
        r["workers"] = json!(2);
        r["cpu_cores"] = json!(5.5);
        record(&paths, &r);
        if i == 1 {
            assert_eq!(request_size(&score(&b), &cfg), 4096)
        }
    }
    assert_eq!(score(&b)["prior_source"], "repository");
    assert_eq!(score(&b)["demand_cores"], 5.5);
    assert_eq!(request_size(&score(&b), &cfg), 2048);
    let outside = keys(root, "test");
    assert_eq!(request_size(&score(&outside), &cfg), 3072);
    assert!(score(&outside)["demand_cores"].is_null());
    review::review_at(&paths, &cfg, now)?;
    fs::write(&paths[0], [])?;
    assert_eq!(score(&b)["prior_samples"], 5);
    assert_eq!(score(&outside)["prior_source"], "tool");
    Ok(())
}

#[test]
fn recent_view_counts_only_finished_starts_and_separates_busy_time() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = vec![temp.path().join("primary"), temp.path().join("fallback")];
    let now = crate::wall();
    let mut r = run(now);
    r["busy_empty_checks"] = json!(6);
    r["quiet_ms"] = json!(31001);
    r["pressure_ms"] = json!(345000);
    r["exclusive_ms"] = json!(4000);
    r["backfill"] = json!(true);
    record(&paths, &r);
    record(&paths, &run(now - 4000.));
    r["run_ms"] = V::Null;
    record(&paths[1..], &r);
    let view = recent(&paths, now);
    assert_eq!(view["started"]["count"], 1);
    assert_eq!(view["started"]["p95_ms"], 350000);
    assert_eq!(view["unstarted"], 1);
    assert_eq!(view["pressure_ms"], 345000);
    assert_eq!(view["lock_ms"], 4000);
    assert_eq!(view["busy_empty_jobs"], 1);
    assert_eq!(view["backfills"], 1);
    assert_eq!(view["quiet_jobs"], 1);
    Ok(())
}

#[test]
fn wait_windows_share_accounting_without_changing_legacy_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = [dir.path().join("primary"), dir.path().join("fallback")];
    let now = crate::wall();
    let started = json!({"lane":"pool", "queued_at":now-10., "run_ms":0, "wait_ms":100,
        "wait_version":1, "exit_code":124, "exclusive_ms":11, "gate_ms":7,
        "sample_ms":13, "pressure_ms":19, "memory_ms":33, "swap_ms":22, "fairness_ms":10});
    record(&paths, &started);
    for fields in [
        json!({"preflight":127}),
        json!({"queue_signal":2}),
        json!({"signal":15}),
        json!({"queue_timeout":true}),
        json!({"exit_code":124}),
    ] {
        let mut r = json!({"lane":"pool","queued_at":now-5.,"run_ms":null,"wait_ms":50,
            "wait_version":1, "memory_ms":40, "gate_ms":10});
        r.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        record(&paths[1..], &r);
    }
    let recent = recent(&paths, now);
    let report = review::review_at(&paths, &policy(), now)?;
    let daily = &report["last_24h"];
    assert_eq!(recent["started"], daily["started"]);
    assert_eq!(recent["started"]["count"], 1);
    assert_eq!(recent["unstarted"], 5);
    assert_eq!(recent["unstarted_wait"], daily["unstarted"]);
    assert_eq!(daily["unstarted"]["total_ms"], 250);
    assert_eq!(daily["started_after_locks"]["total_ms"], 89);
    assert_eq!(daily["started_lock_ms"], recent["lock_ms"]);
    assert_eq!(daily["started_fairness_ms"], recent["fairness_ms"]);
    for window in [&recent, daily] {
        assert_eq!(window["limited"], false);
        assert_eq!(
            window["unstarted_reasons"],
            json!({"preflight":1,"interrupted":2,"timeout":1,"other":1})
        );
        assert_eq!(
            window["waits"]["started"],
            json!({"lock_ms":11,"gate_ms":7,
            "sample_ms":13,"pressure_ms":19,"pressure_by_reason":{"busy":0,"cpu-wait":0,"pressure":0,"slots":0,"unknown":19},"memory_ms":33,"swap_ms":22,
            "fairness_ms":10,"unattributed_ms":7,"partial":false})
        );
        assert_eq!(window["waits"]["unstarted"]["memory_ms"], 200);
        assert_eq!(window["waits"]["unstarted"]["swap_ms"], 0);
        assert_eq!(window["waits"]["unstarted"]["partial"], false);
    }
    Ok(())
}

#[test]
fn wait_windows_use_wall_completion_across_sleep() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = [dir.path().join("primary"), dir.path().join("fallback")];
    let now = crate::wall();
    // Uptime measures active time only. This job resumed and finished
    // recently, despite having entered the queue over a day ago.
    let mut r = json!({"lane":"pool","queued_at":now-90000.,"wait_ms":120,"run_ms":300});
    record(&paths, &r);
    r["finished_at"] = json!(now - 2.);
    record(&paths, &r);
    let report = review::review_at(&paths, &policy(), now)?;
    for window in [&recent(&paths, now), &report["last_24h"]] {
        assert_eq!(window["started"]["count"], 1);
        assert_eq!(window["started"]["total_ms"], 120);
    }
    Ok(())
}

#[test]
fn wait_windows_keep_legacy_totals_and_distinguish_incomplete_coverage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = [dir.path().join("primary"), dir.path().join("fallback")];
    let now = crate::wall();
    let old = json!({"lane":"pool","queued_at":now-5.,"run_ms":1,"wait_ms":600,"memory_ms":400});
    fs::write(
        &paths[0],
        format!("{{\"cpu_cores\":Infinity,{}\n", &old.to_string()[1..]),
    )?;
    let initial = recent(&paths, now);
    assert_eq!(initial["limited"], false);
    assert_eq!(initial["waits"]["started"]["partial"], true);
    record(
        &paths,
        &json!({"lane":"direct","queued_at":now-5.,"run_ms":1,"wait_ms":60}),
    );
    record(&paths, &json!({"queued_at":now-5.,"run_ms":1,"wait_ms":60}));
    record(
        &paths,
        &json!({"lane":"pool","queued_at":now-5.,"wait_ms":60}),
    );
    fs::write(&paths[1], b"bad json\n\n")?;
    record(
        &paths,
        &json!({"lane":"pool","queued_at":now-5.,"run_ms":null,"wait_ms":4,
        "wait_version":1,"exclusive_ms":50,"memory_ms":10,"swap_ms":20}),
    );
    let recent = recent(&paths, now);
    let report = review::review_at(&paths, &policy(), now)?;
    for window in [&recent, &report["last_24h"]] {
        assert_eq!(window["limited"], true);
        assert_eq!(window["started"]["total_ms"], 600);
        let started = &window["waits"]["started"];
        assert_eq!(started["memory_ms"], 400);
        assert_eq!(started["unattributed_ms"], 200);
        assert_eq!(started["partial"], true);
        let left = &window["waits"]["unstarted"];
        assert_eq!(left["partial"], true);
        assert_eq!(left["lock_ms"], 4);
        assert_eq!(left["memory_ms"], 0);
        assert_eq!(left["swap_ms"], 0);
    }
    Ok(())
}

#[test]
fn truncated_tail_does_not_limit_the_daily_window() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = [dir.path().join("primary"), dir.path().join("fallback")];
    let now = crate::wall();
    let mut long = run(now);
    long["padding"] = json!("x".repeat(256 * 1024));
    record(&paths, &long);
    record(&paths, &run(now - 1.));
    let hour = recent(&paths, now);
    assert_eq!(hour["limited"], true);
    assert_eq!(hour["started"]["count"], 1);
    let report = review::review_at(&paths, &policy(), now)?;
    assert_eq!(report["last_24h"]["limited"], false);
    assert_eq!(report["last_24h"]["started"]["count"], 2);
    Ok(())
}

#[test]
fn excess_cpu_is_independent_of_supported_worker_memory_limit() {
    let cfg = policy();
    let key = "a".repeat(64);
    let mut rows = vec![run(1000.), run(2000.), run(3000.)];
    for r in &mut rows {
        r["workers"] = json!(6);
        r["cpu_cores"] = json!(4.5)
    }
    let mut f = predict(&rows, &cfg, None);
    refine(&mut f, &rows, &key, "suite", &cfg);
    assert_eq!(f["memory_workers"], 6);
    rows[0]["sustained_cores"] = json!(10.);
    rows[1]["sustained_cores"] = json!(9.);
    let mut f = predict(&rows, &cfg, None);
    refine(&mut f, &rows, &key, "suite", &cfg);
    assert_eq!(f["demand_cores"], 9.);
    assert!(f["memory_workers"].is_null());
    assert!(f["scaled_workers"].is_null());
}
