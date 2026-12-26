use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

fn policy() -> V {
    json!({"enabled":true,"window":12,"days":30,"min_samples":3,"light_mib":768,"heavy_mib":1536,
        "light_seconds":10,"heavy_seconds":30,"light_cores":1.2,"heavy_cores":1.75,
        "reserve_mib":8192,"cold_light_mib":768,"cold_heavy_mib":4096,"padding_pct":25,
        "swap_burst_mib":128,"swap_hold_seconds":10})
}

fn run(now: f64) -> V {
    json!({"profile":"a".repeat(64),"queued_at":now-500.,"run_ms":2000,"wait_ms":350000,
           "cpu_cores":0.5,"peak_mib":200,"exit_code":0,"partial_tree":false,"lane":"heavy",
           "can_demote":true,"argv":"not-to-be-stored"})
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
    for x in [V::Null, json!({}), json!({"history":{"enabled":false}})] {
        assert_eq!(history_policy(&x).unwrap(), V::Null);
    }
    let mut cfg = policy();
    assert_eq!(history_policy(&json!({"history":cfg})).unwrap(), cfg);
    for (k, v) in [
        ("min_samples", json!(1)),
        ("light_cores", json!(2)),
        ("reserve_mib", json!(false)),
        ("window", json!(101)),
        ("recheck_seconds", json!(61)),
        ("enabled", V::Null),
    ] {
        cfg = policy();
        cfg[k] = v;
        assert!(history_policy(&json!({"history":cfg})).is_err(), "{k}");
    }
}

#[test]
fn promotions_recover_on_complete_samples_and_never_demote_gates() {
    let cfg = policy();
    let small = run(crate::wall());
    let args = ["eslint".into(), "src".into()];
    let tiny = vec![small.clone(); 3];
    assert_eq!(vote(&tiny[..2], &cfg), None);
    assert_eq!(vote(&tiny, &cfg), Some("history-small"));
    assert_eq!(
        learned_lane(&args, "checks", "heavy", "checks", None, &tiny, &cfg).0,
        "light"
    );
    assert_eq!(
        learned_lane(
            &args,
            "checks",
            "heavy",
            "forced-heavy",
            Some("--heavy"),
            &tiny,
            &cfg
        )
        .0,
        "heavy"
    );
    assert_eq!(
        learned_lane(
            &["make".into()],
            "build",
            "heavy",
            "build",
            None,
            &tiny,
            &cfg
        )
        .0,
        "heavy"
    );
    for (metric, v, choice) in [
        ("peak_mib", json!(1536), "history-mib"),
        ("cpu_cores", json!(1.75), "history-cores"),
        ("run_ms", json!(30000), "history-seconds"),
    ] {
        let mut cases = tiny.clone();
        cases[0][metric] = v;
        cases[0]["partial_tree"] = json!(true);
        assert_eq!(vote(&cases, &cfg), Some(choice));
        assert_eq!(
            learned_lane(
                &args,
                "single-check",
                "light",
                "single-check",
                Some("--light"),
                &cases,
                &cfg
            ),
            ("heavy".into(), choice.into())
        );
        cases.push(small.clone());
        assert_eq!(vote(&cases, &cfg), Some("history-small"));
    }
    let mut partial = small;
    partial["partial_tree"] = json!(true);
    assert_eq!(vote(&vec![partial.clone(); 3], &cfg), None);
    partial["partial_tree"] = json!(false);
    partial["run_ms"] = json!(11000);
    assert_eq!(vote(&vec![partial; 3], &cfg), Some("history-sustained"));
}

#[test]
fn forecast_handles_cold_start_latest_and_percentile() {
    let cfg = policy();
    assert_eq!(predict(&[], &cfg), json!({"samples":0}));
    let mut rows = vec![run(crate::wall()); 12];
    rows[0]["peak_mib"] = json!(8000);
    rows[1]["peak_mib"] = json!(500);
    rows[2]["partial_tree"] = json!(true);
    rows[11]["run_ms"] = json!(3123);
    let forecast = predict(&rows, &cfg);
    assert_eq!(
        forecast,
        json!({"samples":12,"complete":11,"peak_mib":500,
                  "cpu_cores":0.5,"seconds":3.123,"padded_mib":625})
    );
    assert_eq!(request_size(&forecast, &cfg, "heavy"), 625);
    assert_eq!(
        request_size(&predict(&rows[1..4], &cfg), &cfg, "heavy"),
        4096
    );
    rows[11]["peak_mib"] = json!(8400);
    assert_eq!(predict(&rows, &cfg)["padded_mib"], 10500);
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
    let (rows, daily) = recent_runs(&paths, &a, &cfg, Some(&b));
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
    assert!(recent_runs(&paths[..1], &a, &cfg, None).0.is_empty());
}

#[test]
fn review_uses_original_lane_atomic_private_snapshot_and_live_override() {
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
    assert_eq!(report["promote"], 1);
    assert_eq!(report["demote"], 1);
    assert_eq!(report["last_24h"]["heavy"]["over_300s"], 4);
    assert_eq!(report["last_24h"]["light"]["count"], 3);
    assert_eq!(report["moved_24h"], 1);
    assert_eq!(report["moved_failed_24h"], 1);
    assert_eq!(report["borrowed_24h"], 1);
    assert_eq!(report["excluded_24h"], 3);
    assert_eq!(latest_review(&paths), report);
    assert_eq!(
        review::review_at(&paths, &cfg, now).unwrap()["already_checked"],
        true
    );
    let db = review_path(&paths);
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(memchr::memmem::find(&fs::read(&db).unwrap(), b"not-to-be-stored").is_none());
    for log in &paths {
        fs::write(log, []).unwrap();
    }
    let (rows, n) = recent_runs(&paths, &key, &cfg, None);
    assert_eq!(n, 3);
    assert_eq!(vote(&rows, &cfg), Some("history-small"));
    let mut new = run(now + 490.);
    new["wait_ms"] = json!(0);
    new["cpu_cores"] = json!(2);
    record(&paths, &new);
    assert_eq!(
        vote(&recent_runs(&paths, &key, &cfg, None).0, &cfg),
        Some("history-cores")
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
    assert_eq!(recent_runs(&paths, &key, &cfg, None).0.len(), 1);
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
        recent_runs(&paths, &"a".repeat(64), &policy(), None)
            .0
            .len(),
        1
    );
    assert!(review_queue(&paths, &policy()).is_err());
    assert!(!review_path(&paths).exists());
}
