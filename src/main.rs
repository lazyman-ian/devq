//! Machine-local scheduler for finite jobs. The production build always uses the
//! Darwin per-user lock directory, independent of HOME, cwd and sandbox TMPDIR.
mod argv;
mod child;
mod commands;
mod history;
mod host;
mod plugins;
mod scheduler;
mod status;

use anyhow::{ensure, Context, Result};
use child::capture;
use serde_json::{json, Value as V};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn home() -> PathBuf {
    env::home_dir().expect("cannot determine home directory")
}
fn bin_dir() -> PathBuf {
    let path = env::current_exe().expect("cannot resolve devq path");
    // Darwin can report the invocation symlink, not the image directory.
    fs::canonicalize(&path)
        .unwrap_or(path)
        .parent()
        .unwrap()
        .to_owned()
}
fn asset(name: &str) -> PathBuf {
    let sibling = bin_dir().join(name);
    #[cfg(any(test, debug_assertions))]
    if !sibling.is_file() {
        return Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(name);
    }
    sibling
}

fn policy_data() -> Result<V> {
    let root = home();
    for file in [
        ".config/devq/config.json",
        ".agents/config/local-workloads.json",
    ] {
        let path = root.join(file);
        match fs::read(&path) {
            Ok(data) => {
                return serde_json::from_slice(&data)
                    .with_context(|| format!("parse {}", path.display()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        }
    }
    Ok(serde_json::from_str(include_str!(
        "../examples/default.json"
    ))?)
}
fn wall() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn monotonic() -> f64 {
    // CLOCK_UPTIME_RAW uses the same uptime as CPython's mach_absolute_time.
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    assert_eq!(rc, 0);
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}
fn check_cancel() -> Result<()> {
    ensure!(child::received().is_none(), "interrupted");
    Ok(())
}

fn lock_path() -> Result<PathBuf> {
    #[cfg(feature = "fixtures")]
    if let Some(path) = env::var_os("DEVQ_FIXTURE_LOCK") {
        return Ok(path.into());
    }
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n > 1 && n <= buf.len() {
        buf.truncate(n - 1)
    } else {
        buf = capture(
            &["/usr/bin/getconf".into(), "DARWIN_USER_TEMP_DIR".into()],
            3,
            None,
        )?;
        while buf.last() == Some(&b'\n') {
            buf.pop();
        }
    }
    let root = PathBuf::from(std::ffi::OsString::from_vec(buf));
    ensure!(
        root.is_absolute(),
        "cannot resolve the canonical per-user temporary directory"
    );
    Ok(root.join("dev-limit-heavy-checks.lock"))
}

struct Policy {
    workers: usize,
    light: usize,
    heavy: usize,
    adaptive: V,
    cfg: V,
}
impl Policy {
    fn load() -> Result<Self> {
        Self::parse(policy_data()?)
    }
    fn parse(mut data: V) -> Result<Self> {
        let count = |key: &str, default: u64| -> Result<usize> {
            let n = data
                .get(key)
                .map(|v| v.as_u64().unwrap_or(0))
                .unwrap_or(default);
            ensure!(
                n > 0 && n <= i32::MAX as u64,
                "policy field {key} must be a positive integer"
            );
            Ok(n as usize)
        };
        let (workers, light, heavy) = (
            count("workers", 0)?,
            count("light_jobs", 2)?,
            count("heavy_jobs", 1)?,
        );
        let mut adaptive = data
            .get_mut("adaptive")
            .map(V::take)
            .unwrap_or_else(|| json!({}));
        ensure!(
            adaptive.is_object() && adaptive.get("enabled").is_none_or(V::is_boolean),
            "adaptive.enabled must be boolean"
        );
        ensure!(
            adaptive.get("borrow_idle").is_none_or(V::is_boolean),
            "adaptive.borrow_idle must be boolean"
        );
        ensure!(
            adaptive.get("short_spare").is_none_or(V::is_boolean),
            "adaptive.short_spare must be boolean"
        );
        if adaptive["enabled"] == true {
            let [expand, reduce, busy, stable, max] = [
                "expand_below",
                "reduce_at",
                "busy_at",
                "stable_seconds",
                "max_heavy",
            ]
            .map(|k| adaptive[k].as_u64().unwrap_or(0));
            ensure!(
                0 < expand
                    && expand < reduce
                    && reduce < busy
                    && busy <= 100
                    && (2..=120).contains(&stable)
                    && max == heavy as u64 + 1,
                "invalid adaptive thresholds, stability interval or extra slot"
            );
        } else {
            adaptive = V::Null
        }
        let cfg = history::history_policy(&adaptive)?;
        Ok(Self {
            workers,
            light,
            heavy,
            adaptive,
            cfg,
        })
    }
}

struct Job {
    kind: String,
    lane: String,
    reason: String,
    workers: usize,
    locks: Vec<String>,
    plan: V,
    daily: usize,
    tool: String,
    effects: plugins::Effects,
}
impl Job {
    fn classify(
        policy: &Policy,
        base: &Path,
        args: &[String],
        kind: String,
        mode: Option<&str>,
        learn: bool,
        registry: &plugins::Registry,
    ) -> Result<Self> {
        let cwd = env::current_dir()?;
        let effects = commands::effects(registry, args, &cwd);
        let mut workers = policy
            .workers
            .min(effects.max_workers.unwrap_or(usize::MAX));
        let forced = mode == Some("--heavy");
        let manual = mode == Some("--light") && kind == "other" && !commands::shared(args);
        let mut lane = if (commands::is_light(&kind) || manual) && !forced {
            "light"
        } else {
            "heavy"
        }
        .to_string();
        let mut reason = match kind.as_str() {
            _ if forced => "forced-heavy",
            _ if manual => "manual-helper",
            "other" => "unknown-command",
            "checks" | "suite" => "outside-small-file-rules",
            s => s,
        }
        .to_string();
        let tool = commands::tool_family(args);
        let mut plan = V::Null;
        let mut daily = 0;
        let cfg = &policy.cfg;
        if learn && !cfg.is_null() {
            let key = history::profile_key(&cwd, args, &kind);
            let prev = commands::is_light(&kind)
                .then(|| history::profile_key(&cwd, args, &commands::classify(args, false)));
            let (rows, n) =
                history::recent_runs(&history::log_paths(base), &key, cfg, prev.as_deref());
            daily = n;
            let forecast = history::predict(&rows, cfg);
            (lane, reason) = history::learned_lane(args, &kind, &lane, &reason, mode, &rows, cfg);
            if lane == "heavy" && reason.starts_with("history-") {
                workers = 1
            }
            let cold = if reason == "manual-helper" && tool == "shell" {
                "heavy"
            } else {
                &lane
            };
            let need = history::request_size(&forecast, cfg, cold);
            plan = json!({"key":key,"reason":reason,"cfg":cfg,"forecast":forecast,"need":need,
            "slots":{"heavy":policy.adaptive["max_heavy"],"light":policy.light}});
        }
        let locks = if lane == "heavy" {
            commands::exclusive_locks(args, &kind, mode, &cwd, effects.isolated_ports)
        } else {
            Vec::new()
        };
        Ok(Self {
            kind,
            lane,
            workers,
            reason,
            locks,
            plan,
            daily,
            tool,
            effects,
        })
    }
    fn explain(&self, args: &[String], mode: Option<&str>, policy: &Policy) -> V {
        let light = self.lane == "light";
        let mut info = json!({"lane":self.lane,"kind":self.kind,"tool":self.tool,"reason":self.reason,"worker_ceiling":if light{1}else{self.workers}});
        info["plugins"] = json!(self.effects.names);
        info["worker_env"] = json!(self.effects.worker_env);
        #[cfg(feature = "fixtures")]
        if env::var_os("DEVQ_FIXTURE_LOCK_NAMES").is_some() {
            info["fixture_locks"] = json!(self.locks);
        }
        if !light {
            info["locks"] = json!(self
                .locks
                .iter()
                .map(|x| commands::lock_scope(x))
                .collect::<Vec<_>>())
        }
        if !self.plan.is_null() {
            info["may_borrow"] =
                json!(light && scheduler::can_borrow(&self.kind, args, &policy.adaptive));
            if mode != Some("--heavy") {
                if let Some(r) = commands::history_runner(args, &self.kind) {
                    info["history_runner"] = json!(r)
                }
            }
            if !light && policy.adaptive["short_spare"] == true {
                info["short_spare_eligible"] = json!(
                    self.locks.is_empty()
                        && scheduler::short_candidate(args, &self.kind, &self.plan)
                );
            }
            info["daily_samples"] = json!(self.daily);
            info["prediction"] = self.plan["forecast"].clone();
            info["request_mib"] = self.plan["need"].clone();
            info["reserve_mib"] = policy.cfg["reserve_mib"].clone();
            info["available_mib"] = json!(host::vm_snapshot().map(|s| s.0));
            info["memory"] = json!(host::memory_level());
        }
        info
    }
    fn prepare(&self, args: &[String], env: &mut HashMap<String, String>) -> Vec<String> {
        for key in &self.effects.worker_env {
            let limit = env
                .get(key)
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(self.workers)
                .min(self.workers);
            env.insert(key.clone(), limit.to_string());
        }
        commands::prepare(args, env, self.workers, &self.kind)
    }
    fn run(
        mut self,
        policy: &Policy,
        base: &Path,
        args: &[String],
        mut env: HashMap<String, String>,
    ) -> Result<i32> {
        if env.get("DEV_LIMIT_ACTIVE").is_some_and(|v| v == "1") {
            if let Some(cap) = env
                .get("DEV_LIMIT_WORKERS")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|v| *v > 0)
            {
                self.workers = self.workers.min(cap)
            }
            let cmd = self.prepare(args, &mut env);
            return Ok(child::exec(&cmd, &env));
        }
        unsafe {
            libc::umask(0o077);
        }
        child::install_handlers()?;
        let measured = !self.plan.is_null();
        let mut details = json!({});
        let summary = if measured {
            details = json!({"profile":self.plan["key"],"request_mib":self.plan["need"],"samples":self.plan["forecast"]["samples"],
            "reason":self.reason,"can_demote":self.reason!="forced-heavy" && commands::can_demote(args,&self.kind)});
            format!(
                ", samples={} request={} MiB",
                details["samples"], details["request_mib"]
            )
        } else {
            String::new()
        };
        let count = if self.lane == "light" {
            self.workers = 1;
            policy.light
        } else {
            policy.heavy
        };
        eprintln!(
            "devq: {} queue ({}), worker ceiling={}{summary}",
            self.lane, self.reason, self.workers
        );
        let paths = history::log_paths(base);
        let (queued_at, queued) = (wall(), monotonic());
        let mut slot = None;
        let mut started = None;
        let admitted = scheduler::admit(
            base,
            args,
            &self.lane,
            count,
            &self.kind,
            self.workers,
            &self.locks,
            &policy.adaptive,
            &mut self.plan,
            &mut details,
            queued,
        );
        let result = (|| -> Result<i32> {
            let guard = admitted?;
            self.lane = guard.lane.clone();
            self.kind = guard.kind.clone();
            self.workers = guard.workers;
            slot = Some(guard.slot);
            check_cancel()?;
            if let Some(moved) = details.get("moved_ms") {
                eprintln!(
                    "devq: heavy -> light ({}) after {moved} ms",
                    details["reason"].as_str().unwrap_or("")
                );
            }
            env.insert("DEV_LIMIT_ACTIVE".into(), "1".into());
            env.insert("DEV_LIMIT_LANE".into(), self.lane.clone());
            let cmd = self.prepare(args, &mut env);
            let decision = details["decision"]
                .as_str()
                .or_else(|| details["memory_decision"].as_str())
                .unwrap_or("fixed");
            eprintln!(
                "devq: {} slot={} workers={} decision={decision}",
                self.lane, guard.slot, self.workers
            );
            started = Some(monotonic());
            let result = child::run(&cmd, &env, measured, started.unwrap(), &mut details);
            drop(guard);
            result
        })();
        let ended = monotonic();
        let signal = child::received();
        let code = if let Some(sig) = signal {
            128 + sig
        } else {
            result.unwrap_or_else(|e| {
                eprintln!("devq: {e:#}");
                64
            })
        };
        let ms = |secs: f64| (secs * 1000.).round_ties_even() as u64;
        let run = started.map(|t| ms(ended - t));
        let mut row = json!({"queued_at":ms(queued_at) as f64/1000.,"lane":self.lane,"slot":slot,"kind":self.kind,
        "tool":self.tool,"workers":self.workers,"wait_ms":ms(started.unwrap_or(ended)-queued),"run_ms":run,"exit_code":code,"signal":signal});
        row.as_object_mut()
            .unwrap()
            .append(details.as_object_mut().unwrap());
        history::record(&paths, &row);
        if let Some(slot) = slot {
            scheduler::notify_release(base, &self.lane, slot)
        }
        if row.get("moved_ms").is_some() {
            eprintln!(
                "devq: moved job finished (light), exit={code}, run={} ms",
                run.unwrap_or(0)
            )
        }
        Ok(code)
    }
}

fn emit(value: &V) -> Result<i32> {
    writeln!(io::stdout().lock(), "{value}")?;
    Ok(0)
}

fn cli() -> Result<i32> {
    let mut argv = env::args_os();
    let short = argv
        .next()
        .is_some_and(|arg| Path::new(&arg).file_name().is_some_and(|s| s == "devq"));
    let args: Vec<String> = argv.map(argv::decode).collect();
    #[cfg(feature = "fixtures")]
    ensure!(
        env::var_os("DEVQ_FIXTURE_LOCK").is_some_and(|p| Path::new(&p).is_absolute()),
        "test build requires an isolated absolute lock path"
    );
    let mut a = args.as_slice();
    let first = |args: &[String], word: &str| args.first().is_some_and(|s| s == word);
    if a == ["--help"] || a == ["-h"] || (short && a == ["help"]) {
        print!("{}", include_str!("help.txt"));
        return Ok(0);
    }
    if a == ["--version"] || a == ["-V"] {
        println!("devq {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let dir = home().join(".config/devq/plugins.d");
    let registry = plugins::load(&dir)?;
    if short && first(a, "plugins") {
        let list = registry.describe();
        if a == ["plugins", "--json"] {
            return emit(&list);
        }
        ensure!(a.len() == 1, "usage: devq plugins [--json]");
        println!("Plugins in {}", dir.display());
        for entry in list.as_array().unwrap() {
            println!(
                "  {:<9} {}  ({} rules)",
                if entry["enabled"] == true {
                    "enabled"
                } else {
                    "disabled"
                },
                entry["name"].as_str().unwrap(),
                entry["rules"]
            );
        }
        return Ok(0);
    }
    if a == ["--hook"] {
        let payload = serde_json::from_reader(io::stdin().lock()).unwrap_or(V::Null);
        return emit(&commands::hook_result(&payload, &registry));
    }
    let policy = Policy::load()?;
    let base = lock_path()?;
    if first(a, "--status") || short && (a.is_empty() || first(a, "status")) {
        return status::show(&base, &policy, a.get(1..).unwrap_or_default());
    }
    if a == ["--queue-status"] || a == ["--queue-review"] {
        let paths = history::log_paths(&base);
        if a == ["--queue-review"] {
            unsafe {
                libc::umask(0o077);
            }
            return emit(&history::review_queue(&paths, &policy.cfg)?);
        }
        let last = history::latest_review(&paths);
        return emit(&if last.is_null() {
            json!({"not_run":true})
        } else {
            last
        });
    }
    if a == ["--show-policy"] {
        let active = !policy.adaptive.is_null();
        return emit(
            &json!({"workers":policy.workers,"light_jobs":policy.light,"heavy_jobs":policy.heavy,
            "adaptive":policy.adaptive,"sample":active.then(||host::sample(None).1),
            "available_mib":if active {host::vm_snapshot().map(|s|s.0)}else{None},
            "lock_file":base,"timing_logs":history::log_paths(&base)}),
        );
    }
    let human = short && first(a, "why");
    let explain = human || first(a, "--explain");
    if explain {
        a = &a[1..];
    }
    let adapter = first(a, "--git-hook");
    if adapter {
        a = &a[1..];
    }
    let mut mode = a
        .first()
        .map(String::as_str)
        .filter(|v| matches!(*v, "--heavy" | "--light"));
    if mode.is_some() {
        a = &a[1..];
    }
    if first(a, "--") {
        a = &a[1..];
    }
    ensure!(
        !a.is_empty(),
        "Usage: devq [--explain] [--light|--heavy] -- command [arguments...]"
    );
    let env = env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect::<HashMap<_, _>>();
    if !adapter {
        if let Some(reason) = commands::git_route(a) {
            if explain {
                return status::decision(
                    &json!({"lane":"direct","kind":"git","reason":reason,"worker_ceiling":null}),
                    human,
                );
            }
            return Ok(child::exec(a, &env));
        }
    }
    let kind = commands::classify(a, true);
    if !adapter && mode != Some("--heavy") && kind == commands::mobile::DEBUG {
        let effects = commands::effects(&registry, a, &env::current_dir()?);
        // Explicit plugin rules can still request a queued, capped invocation.
        if !effects.hook && effects.max_workers.is_none() && effects.worker_env.is_empty() {
            if explain {
                return status::decision(
                    &json!({"lane":"direct", "kind":kind, "reason":"interactive-debug", "worker_ceiling":null}),
                    human,
                );
            }
            return Ok(child::exec(a, &env));
        }
    }
    let nested = env.get("DEV_LIMIT_ACTIVE").is_some_and(|v| v == "1");
    if adapter {
        if !matches!(kind.as_str(), "git-pre-commit" | "git-pre-push") || explain {
            return Ok(64);
        }
        if !nested {
            eprintln!("devq: queueing {kind} checks")
        }
        mode = Some("--heavy");
    }
    let job = Job::classify(&policy, &base, a, kind, mode, explain || !nested, &registry)?;
    if explain {
        return status::decision(&job.explain(a, mode, &policy), human);
    }
    job.run(&policy, &base, a, env)
}

fn main() {
    let code = match cli() {
        Ok(code) => code,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            0
        }
        Err(e) => {
            eprintln!("devq: {e:#}");
            64
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shipped_policies_are_valid() {
        for text in [
            include_str!("../examples/default.json"),
            include_str!("../examples/history.json"),
        ] {
            let p = Policy::parse(serde_json::from_str(text).unwrap()).unwrap();
            assert_eq!(p.adaptive["enabled"], true);
        }
    }

    #[test]
    fn invalid_config_is_not_silently_disabled() {
        for bad in [
            json!({"workers":false}),
            json!({"workers":1,"adaptive":{"enabled":1}}),
            json!({"workers":1,"adaptive":{"enabled":true}}),
            json!({"workers":0}),
            json!({"workers":1,"adaptive":{"borrow_idle":[]}}),
        ] {
            assert!(Policy::parse(bad).is_err())
        }
    }
    #[test]
    fn legacy_defaults_and_canonical_directory() {
        let p = Policy::parse(json!({"workers":2})).unwrap();
        assert!(p.adaptive.is_null() && p.cfg.is_null());
        assert_eq!((p.light, p.heavy), (2, 1));
        assert!(lock_path().unwrap().is_absolute());
    }
}
