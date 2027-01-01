//! Machine-local scheduler for finite jobs. The production build always uses the
//! Darwin per-user lock directory, independent of HOME, cwd and sandbox TMPDIR.
mod argv;
mod child;
mod clients;
mod commands;
mod history;
mod host;
mod output;
mod platform;
mod plugins;
mod scheduler;
mod setup;
mod status;

pub mod foreground;

use anyhow::{ensure, Context, Result};
use child::capture;
use platform::monotonic;
use serde_json::{json, Value as V};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write},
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
fn check_cancel() -> Result<()> {
    ensure!(child::received().is_none(), "interrupted");
    Ok(())
}

fn lock_path() -> Result<PathBuf> {
    #[cfg(feature = "fixtures")]
    if let Some(path) = env::var_os("DEVQ_FIXTURE_LOCK") {
        return Ok(path.into());
    }
    Ok(platform::queue_dir()?.join("dev-limit-admission.lock"))
}

const SWAP_BURST_MIB: u64 = 128;
const SWAP_HOLD_SECONDS: u64 = 10;

struct Policy {
    workers: usize,
    adaptive: V,
    cfg: V,
}
impl Policy {
    fn load() -> Result<Self> {
        Self::parse(policy_data()?)
    }
    fn parse(mut data: V) -> Result<Self> {
        ensure!(data.is_object(), "policy must be an object");
        let (cores, ram) = host::capacity();
        let workers = data
            .get("workers")
            .map_or(cores as u64, |n| n.as_u64().unwrap_or(0));
        ensure!(
            workers > 0 && workers <= i32::MAX as u64,
            "workers must be a positive integer"
        );
        let adaptive = data
            .get_mut("adaptive")
            .map(V::take)
            .unwrap_or_else(|| json!({}));
        ensure!(adaptive.is_object(), "adaptive must be an object");
        let history = adaptive
            .get("history")
            .cloned()
            .unwrap_or_else(|| json!({}));
        ensure!(history.is_object(), "history must be an object");
        let mut settings = json!({"enabled":true,"short_cpu_trial":false,"window":12,"days":30,"min_samples":3,
                "reserve_mib":(ram/8).clamp(512,8192),"cold_mib":(ram/16).clamp(512,4096),
                "padding_pct":25,"swap_burst_mib":SWAP_BURST_MIB,"swap_hold_seconds":SWAP_HOLD_SECONDS});
        for (key, value) in settings.as_object_mut().unwrap() {
            if let Some(setting) = history.get(key) {
                *value = setting.clone();
            }
        }
        let busy = adaptive
            .get("busy_at")
            .map_or(85, |n| n.as_u64().unwrap_or(0));
        let reduce = adaptive
            .get("reduce_at")
            .map_or(70, |n| n.as_u64().unwrap_or(0));
        ensure!(
            0 < reduce && reduce < busy && busy <= 100,
            "invalid CPU thresholds"
        );
        let pool_cores = (cores * busy as usize / 100).max(1);
        let adaptive = json!({"cores":cores,"pool_cores":pool_cores,"ram_mib":ram,
            "reduce_at":reduce,"busy_at":busy,"history":settings});
        let cfg = history::history_policy(&adaptive)?;
        Ok(Self {
            workers: (workers as usize).min(pool_cores),
            adaptive,
            cfg,
        })
    }
}

struct Job {
    kind: String,
    reason: String,
    workers: usize,
    requirements: commands::requirements::Requirements,
    plan: V,
    daily: usize,
    tool: String,
    effects: plugins::Effects,
}
struct Resolved {
    kind: String,
    effects: plugins::Effects,
    requirements: commands::requirements::Requirements,
    pressure: bool,
}

impl Job {
    fn classify(
        policy: &Policy,
        base: &Path,
        args: &[String],
        kind: String,
        mode: Option<&str>,
        learn: bool,
        effects: plugins::Effects,
    ) -> Result<Self> {
        let cwd = env::current_dir()?;
        let requirements = commands::requirements::resolve(
            args,
            &kind,
            mode,
            &cwd,
            &effects,
            effects.sources.is_some(),
        );
        let pressure = learn
            && commands::scripts::inspect(&cwd, args) == Some(commands::scripts::Work::Pressure);
        Self::forecast(
            policy,
            base,
            args,
            mode,
            learn,
            Resolved {
                kind,
                effects,
                requirements,
                pressure,
            },
        )
    }

    fn forecast(
        policy: &Policy,
        base: &Path,
        args: &[String],
        mode: Option<&str>,
        learn: bool,
        resolved: Resolved,
    ) -> Result<Self> {
        let Resolved {
            kind,
            effects,
            requirements,
            pressure,
        } = resolved;
        let cwd = env::current_dir()?;
        let mut workers = policy
            .workers
            .min(effects.max_workers.unwrap_or(usize::MAX));
        if mode == Some("--single") {
            workers = 1;
        }
        let mut reason = String::from("load-balanced");
        let tool = commands::tool_family(args);
        let mut plan = V::Null;
        let mut trial = None;
        let mut daily = 0;
        let cfg = &policy.cfg;
        if learn {
            let key = history::profile_key(&cwd, args, &kind);
            let family = history::family_key(&cwd, args, &kind, &tool);
            let prev = commands::is_bounded(&kind)
                .then(|| history::profile_key(&cwd, args, &commands::classify(args, false)));
            let scope = history::scope_key(&cwd, args, &kind, &tool);
            let history::Recent {
                prior,
                rows,
                daily: n,
                shared,
                retry,
                last_failure,
                demand,
            } = if cfg["enabled"] == false {
                history::Recent::default()
            } else {
                history::scoped_runs(
                    &history::log_paths(base),
                    &key,
                    cfg,
                    prev.as_deref(),
                    &family,
                    scope.as_deref(),
                )
            };
            daily = n;
            let mut forecast = history::predict(&rows, cfg, shared.then_some(key.as_str()));
            if demand > forecast["cpu_cores"].as_f64().unwrap_or_default() {
                forecast["demand_cores"] = json!(demand);
                if retry {
                    forecast["retry_cores"] = json!(demand)
                }
            }
            history::refine(&mut forecast, &rows, &key, &kind, cfg);
            if cfg["short_cpu_trial"] == true && !shared && !retry {
                trial = history::short_cpu_target(
                    &rows,
                    &key,
                    &forecast,
                    cfg["min_samples"].as_u64().unwrap() as usize,
                    last_failure,
                );
            }
            // Never discount measured demand for opaque launchers.
            if shared
                || !matches!(
                    tool.as_str(),
                    "jest" | "vitest" | "go" | "swift" | "xcodebuild"
                )
            {
                let map = forecast.as_object_mut().unwrap();
                map.remove("scaled_workers");
                map.remove("memory_workers");
            }
            let related = if cfg["enabled"] == true {
                history::related_keys(&cwd, args, &kind, &tool)
            } else {
                json!({})
            };
            if rows.is_empty() && !retry && cfg["enabled"] == true {
                if history::cold_start(&mut forecast, &prior, cfg) {
                    forecast["prior_source"] = json!("operation");
                    reason = "operation-history".into();
                } else if let Some(source) = history::fallback(
                    &history::log_paths(base),
                    cfg,
                    &related,
                    &tool,
                    &kind,
                    &mut forecast,
                ) {
                    reason = source.into()
                }
            }
            if let Some(limit) = forecast["observed_worker_limit"].as_u64() {
                workers = workers.min(limit as usize);
            }
            if forecast["spare_workers"] == true
                || forecast["complete"].as_u64().unwrap_or(0)
                    >= cfg["min_samples"].as_u64().unwrap()
            {
                reason = "resource-history".into();
                if let Some(cap) = history::worker_cap(&rows, &forecast, cfg) {
                    workers = workers.min(cap);
                }
            }
            if shared {
                reason = "family-history".into();
            }
            let need = history::request_size(&forecast, cfg);
            plan = json!({"key":key,"family":family,"scope":scope,"related":related,"cfg":cfg,"forecast":forecast,"need":need});
        }
        if learn && pressure {
            plan["pressure_test"] = json!(true);
        }
        if let Some(target) =
            trial.filter(|_| requirements.locks.names.is_empty() && plan["pressure_test"] != true)
        {
            plan["short_cpu_trial"] = json!({
                "original_cores":target + 1, "required_cores":target,
                "after_cpu_wait_ms":scheduler::SHORT_CPU_WAIT_MS
            });
        }
        Ok(Self {
            kind,
            workers,
            reason,
            requirements,
            plan,
            daily,
            tool,
            effects,
        })
    }
    fn explain(&self, args: &[String], policy: &Policy) -> V {
        let mut info = json!({"lane":"pool","kind":self.kind,"tool":self.tool,"reason":self.reason,"worker_ceiling":self.workers});
        info["plugins"] = json!(self.effects.names);
        info["worker_env"] = json!(self.effects.worker_env);
        if let Some(sources) = &self.effects.sources {
            info["rule_trace"] =
                json!({"version":1, "sources":sources, "resources":self.requirements.causes});
        }
        #[cfg(feature = "fixtures")]
        if env::var_os("DEVQ_FIXTURE_LOCK_NAMES").is_some() {
            info["fixture_locks"] = json!(self.requirements.locks.names);
        }
        self.requirements.locks.describe(&mut info);
        info["locks"] = json!(self
            .requirements
            .locks
            .names
            .iter()
            .map(|x| commands::lock_scope(x))
            .collect::<Vec<_>>());
        info["cores"] = policy.adaptive["cores"].clone();
        info["ram_mib"] = policy.adaptive["ram_mib"].clone();
        if let Some(r) = self.history_runner(args) {
            info["history_runner"] = json!(r);
        }
        if !self.plan.is_null() {
            if self.plan["pressure_test"] == true {
                info["pressure_test"] = json!(true)
            }
            if let Some(trial) = self.plan.get("short_cpu_trial") {
                info["short_cpu_trial"] = trial.clone();
            }
            info["daily_samples"] = json!(self.daily);
            info["prediction"] = self.plan["forecast"].clone();
            let (initial, settled) =
                scheduler::Forecast::from_plan(&self.plan, &policy.adaptive).startup_range();
            info["required_cores"] = json!(initial);
            info["settled_cores"] = json!(settled);
            info["request_mib"] = self.plan["need"].clone();
            info["reserve_mib"] = policy.cfg["reserve_mib"].clone();
            info["available_mib"] = json!(host::vm_snapshot().map(|s| s.0));
            info["memory"] = json!(host::memory_level());
        }
        info
    }
    fn history_runner(&self, args: &[String]) -> Option<String> {
        commands::history_runner(args, &self.kind, self.requirements.shared_service_match)
    }

    // Recheck the tool target at launch, with the original service classification.
    fn prepare_child(&self, args: &[String], env: &mut HashMap<String, String>) -> Vec<String> {
        let cmd = self.prepare(args, env);
        if self.history_runner(args).as_deref() == Some("jest") {
            commands::limits::ensure_jest_preload(env);
        }
        cmd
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
    fn timing_details(&self, policy: &Policy) -> V {
        let mut details = json!({});
        if !self.plan.is_null() && policy.cfg["enabled"] == true {
            details = json!({"profile":self.plan["key"],"family":self.plan["family"],"request_mib":self.plan["need"],"samples":self.plan["forecast"]["samples"],"reason":self.reason});
            if self.plan["scope"].is_string() {
                details["scope_key"] = self.plan["scope"].clone();
            }
            if let Some(keys) = self.plan["related"].as_object() {
                for (k, v) in keys {
                    details[k] = v.clone();
                }
            }
            for field in [
                "prior_samples",
                "prior_source",
                "cpu_cores",
                "peak_mib",
                "seconds",
            ] {
                if let Some(v) = self.plan["forecast"].get(field) {
                    details[format!("forecast_{field}")] = v.clone();
                }
            }
        }
        details
    }
    fn run(
        mut self,
        policy: &Policy,
        base: &Path,
        args: &[String],
        mut env: HashMap<String, String>,
        max_wait_ms: Option<u64>,
    ) -> Result<i32> {
        if env.get("DEV_LIMIT_ACTIVE").is_some_and(|v| v == "1") {
            if let Some(cap) = env
                .get("DEV_LIMIT_WORKERS")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|v| *v > 0)
            {
                self.workers = self.workers.min(cap)
            }
            let cmd = self.prepare_child(args, &mut env);
            return Ok(child::exec(&cmd, &env));
        }
        unsafe {
            libc::umask(0o077);
        }
        child::install_handlers()?;
        let measured = !self.plan.is_null() && policy.cfg["enabled"] == true;
        let mut details = self.timing_details(policy);
        output::queued(&self.reason, self.workers, &details);
        let paths = history::log_paths(base);
        let (queued_at, queued) = (wall(), monotonic());
        let wait = scheduler::Wait::new(queued, max_wait_ms);
        details["wait_version"] = json!(1);
        if let Some(ms) = max_wait_ms {
            details["max_wait_ms"] = json!(ms);
        }
        let locks = std::mem::take(&mut self.requirements.locks);
        let mut resources = scheduler::Resources::new(base, &locks.names);
        let mut slot = None;
        let mut started = None;
        let result = (|| -> Result<i32> {
            if let Some(code) = child::preflight(&args[0]) {
                details["preflight"] = json!(code);
                return Ok(code);
            }
            locks.describe(&mut details);
            // Keep live command labels out of the timing record in details.
            self.plan["command"] = json!(commands::summary::waiting(args));
            let admitted = scheduler::admit(
                base,
                self.workers,
                &mut resources,
                &policy.adaptive,
                &self.plan,
                &mut details,
                wait,
            );
            let mut guard = admitted?;
            self.workers = guard.workers;
            slot = Some(guard.slot);
            check_cancel()?;
            env.insert("DEV_LIMIT_ACTIVE".into(), "1".into());
            env.insert("DEV_LIMIT_LANE".into(), "pool".into());
            let cmd = self.prepare_child(args, &mut env);
            guard.publish_command(&cmd);
            output::admitted(
                guard.slot,
                self.workers,
                details["decision"].as_str().unwrap(),
            );
            let result = child::run(&cmd, &env, &mut guard, measured, &mut started, &mut details);
            drop(guard);
            result
        })();
        let ended = monotonic();
        let finished_at = wall();
        resources.recorder.finish(&mut details);
        let signal = child::received();
        let code = if let Some(sig) = signal {
            if started.is_none() {
                details["queue_signal"] = json!(sig);
            }
            128 + sig
        } else if result
            .as_ref()
            .is_err_and(|e| e.is::<scheduler::QueueTimeout>())
        {
            details["queue_timeout"] = json!(true);
            eprintln!(
                "devq: {}, waited={}ms",
                output::Style::for_stream(&io::stderr())
                    .error("queue timeout, command not started"),
                wait.elapsed_ms()
            );
            124
        } else {
            result.unwrap_or_else(|e| {
                output::error(&e);
                64
            })
        };
        let ms = |secs: f64| (secs * 1000.).round_ties_even() as u64;
        let run = started.map(|t| ms(ended - t));
        let mut row = json!({"queued_at":ms(queued_at) as f64/1000.,"finished_at":ms(finished_at) as f64/1000.,
        "lane":"pool","slot":slot,"kind":self.kind,
        "tool":self.tool,"workers":self.workers,"wait_ms":ms(started.unwrap_or(ended)-queued),"run_ms":run,"exit_code":code,"signal":signal});
        row.as_object_mut()
            .unwrap()
            .append(details.as_object_mut().unwrap());
        forecast_errors(&mut row);
        history::record(&paths, &row);
        if let Some(slot) = slot {
            scheduler::notify_release(base, slot)
        }
        Ok(code)
    }
}

fn forecast_errors(row: &mut V) {
    if let (Some(cpu), Some(rss)) = (row["cpu_cores"].as_f64(), row["peak_mib"].as_f64()) {
        if let Some(pred) = row["forecast_cpu_cores"].as_f64() {
            row["cpu_error_milli"] = json!(((cpu - pred) * 1000.).round() as i64)
        }
        if let Some(pred) = row["forecast_peak_mib"].as_f64() {
            row["peak_error_mib"] = json!((rss - pred).round() as i64)
        }
        if let Some(need) = row["request_mib"].as_f64() {
            row["memory_gap_mib"] = json!((rss - need).round() as i64)
        }
    }
}

fn emit(value: &V) -> Result<i32> {
    writeln!(io::stdout().lock(), "{value}")?;
    Ok(0)
}

fn parse_max_wait(value: &str) -> Result<u64> {
    let error = "--max-wait expects a positive whole duration, for example 250ms, 30s or 2m";
    let (n, scale) = [("ms", 1), ("s", 1000), ("m", 60_000)]
        .into_iter()
        .find_map(|(unit, scale)| value.strip_suffix(unit).map(|s| (s, scale)))
        .context(error)?;
    ensure!(n.bytes().all(|b| b.is_ascii_digit()), "{error}");
    n.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|&ms| ms > 0)
        .context(error)
}

fn inspect_plugins(
    args: &[String],
    catalog: &plugins::Catalog,
    installed: Option<&plugins::Registry>,
    home: impl Fn() -> PathBuf,
    emit: impl FnOnce(&V) -> Result<i32>,
) -> Result<i32> {
    let (options, json) = match args {
        [rest @ .., flag] if flag == "--json" => (rest, true),
        _ => (args, false),
    };
    let (path, list) = match options {
        [] => {
            let dir = home().join(".config/devq/plugins.d");
            let list = match installed {
                Some(r) => r.describe(),
                None => plugins::load(&dir, catalog)?.describe(),
            };
            (dir, list)
        }
        [check, path] if check == "check" && !path.starts_with('-') => {
            let path = PathBuf::from(argv::encode(path).into_owned());
            let list = plugins::check(&path, catalog)?;
            (path, list)
        }
        [action] if action == "capabilities" => {
            let list = catalog.describe();
            if json || output::agent() {
                return emit(&list);
            }
            for entry in list.as_array().unwrap() {
                println!(
                    "{}\t{}\t{}",
                    output::text(&entry["kind"]),
                    output::text(&entry["field"]),
                    output::text(&entry["provider"])
                );
            }
            return Ok(0);
        }
        _ => anyhow::bail!("usage: devq plugins [capabilities | check DIRECTORY] [--json]"),
    };
    if json || output::agent() {
        return emit(&list);
    }
    output::plugins(&path, &list, !options.is_empty())
}

fn cli(
    mut argv: impl Iterator<Item = std::ffi::OsString>,
    home: impl Fn() -> PathBuf,
    input: impl io::Read,
    emit: impl FnOnce(&V) -> Result<i32>,
) -> Result<i32> {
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
        return output::help();
    }
    let catalog = plugins::Catalog::new(&[])?;
    if short && (first(a, "init") || first(a, "doctor")) {
        return setup::run(a, &home(), &catalog);
    }
    if short && first(a, "plugins") {
        return inspect_plugins(&a[1..], &catalog, None, home, emit);
    }
    if a == ["--version"] || a == ["-V"] {
        println!("devq {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let dir = home().join(".config/devq/plugins.d");
    let registry = plugins::load(&dir, &catalog)?;
    if a == ["--hook"] {
        let payload = serde_json::from_reader(io::BufReader::new(input)).unwrap_or(V::Null);
        return emit(&clients::pre_tool_use(
            &payload,
            &registry,
            Path::new("devq"),
        ));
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
        let (_, sample) = host::sample(None, || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            Ok(())
        })?;
        return emit(
            &json!({"scheduler":"balanced","workers":policy.workers,"adaptive":policy.adaptive,
            "sample":sample,"available_mib":host::vm_snapshot().map(|s|s.0),
            "lock_file":base,"timing_logs":history::log_paths(&base)}),
        );
    }
    let why = short && first(a, "why");
    let explain = why || first(a, "--explain");
    if explain {
        a = &a[1..];
    }
    let adapter = first(a, "--git-hook");
    if adapter {
        a = &a[1..];
    }
    let mut mode = None;
    let mut max_wait_ms = None;
    let mut json = false;
    let mut rules = false;
    while let Some(arg) = a.first().map(String::as_str) {
        if why && arg == "--json" {
            ensure!(!json, "use --json only once");
            json = true;
        } else if why && arg == "--rules" {
            ensure!(!rules, "use --rules only once");
            rules = true;
        } else if matches!(arg, "--exclusive" | "--single") {
            ensure!(mode.is_none(), "choose either --single or --exclusive");
            mode = Some(arg);
        } else if arg == "--max-wait" || arg.starts_with("--max-wait=") {
            ensure!(max_wait_ms.is_none(), "use --max-wait only once");
            let raw = match arg.strip_prefix("--max-wait=") {
                Some(raw) => raw,
                None => {
                    a = &a[1..];
                    a.first().context("missing duration for --max-wait")?
                }
            };
            max_wait_ms = Some(parse_max_wait(raw)?);
        } else {
            break;
        }
        a = &a[1..];
    }
    ensure!(!rules || json, "--rules requires why --json");
    let human = why && !json && !output::agent();
    if first(a, "--") {
        a = &a[1..];
    }
    ensure!(
        !a.is_empty(),
        "Usage: devq [--explain] [--single|--exclusive] [--max-wait 30s] -- command [arguments...]"
    );
    let env = env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect::<HashMap<_, _>>();
    let direct = |kind: &str, reason: &str| {
        let mut info = json!({"lane":"direct","kind":kind,"reason":reason,"worker_ceiling":null});
        if rules {
            info["rule_trace"] = json!({"version":1,"route":reason,"sources":[],"resources":[]});
        }
        status::decision(&info, human)
    };
    if !adapter {
        if let Some(reason) = commands::git_route(a) {
            if explain {
                return direct("git", &reason);
            }
            return Ok(child::exec(a, &env));
        }
    }
    let kind = commands::classify(a, true);
    let cwd = env::current_dir()?;
    let effects = commands::evaluate(&registry, a, &cwd, rules);
    if !adapter && mode != Some("--exclusive") && kind == commands::mobile::DEBUG {
        // Explicit plugin rules can still request a queued, capped invocation.
        if !effects.hook && effects.max_workers.is_none() && effects.worker_env.is_empty() {
            if explain {
                return direct(&kind, "interactive-debug");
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
        mode = Some("--exclusive");
    }
    let job = Job::classify(&policy, &base, a, kind, mode, explain || !nested, effects)?;
    if explain {
        let mut info = job.explain(a, &policy);
        #[cfg(feature = "fixtures")]
        if rules {
            if let Some(path) = env::var_os("DEVQ_FIXTURE_POLICY") {
                info["rule_trace"]["shadow"] = plugins::proposal::shadow(
                    plugins::proposal::Trial::example(&plugins::read_document(Path::new(&path))?),
                    a,
                    &job.kind,
                    mode,
                    &cwd,
                    &job.effects,
                    &job.requirements.locks,
                )?;
            }
        }
        if let Some(ms) = max_wait_ms {
            info["max_wait_ms"] = json!(ms);
        }
        return status::decision(&info, human);
    }
    job.run(&policy, &base, a, env, max_wait_ms)
}

/// Statically assembled distributions must never fall back to the old queue.
pub fn run(extensions: &[&dyn foreground::Plugin]) -> ! {
    exit(foreground::dispatch(extensions))
}

/// Historical protocol regression tests run in a separate, isolated executable.
/// Never provide a second execution path in the installed CLI.
#[doc(hidden)]
pub fn reference_tests() -> ! {
    if !cfg!(feature = "fixtures") {
        exit(Err(anyhow::anyhow!(
            "the reference harness requires isolated fixtures"
        )));
    }
    exit(cli(env::args_os(), home, io::stdin(), emit))
}

fn exit(result: Result<i32>) -> ! {
    let code = match result {
        Ok(code) => code,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            0
        }
        Err(e) => {
            output::error(&e);
            64
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "fixtures"))]
    #[test]
    fn candidate_plugins_do_not_require_a_home_directory() -> Result<()> {
        let draft = tempfile::tempdir()?;
        let args = [
            "devq",
            "plugins",
            "check",
            draft.path().to_str().unwrap(),
            "--json",
        ];
        let result = cli(
            args.into_iter().map(Into::into),
            || panic!("read user home"),
            io::empty(),
            |list| {
                assert_eq!(list, &json!([]));
                Ok(0)
            },
        )?;
        assert_eq!(result, 0);
        Ok(())
    }

    #[cfg(not(feature = "fixtures"))]
    #[test]
    fn hook_dispatch_reads_user_rules_and_ignores_malformed_input() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plugins = root.path().join(".config/devq/plugins.d");
        fs::create_dir_all(&plugins)?;
        fs::write(
            plugins.join("example.json"),
            r#"{"version":4,"name":"example","rules":[{"when":{"command":"verify-example"},"require":{"hook":true}}]}"#,
        )?;
        for (input, denied) in [
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"verify-example"}}"#,
                true,
            ),
            (r#"{"tool_name":"Bash","tool_input":"#, false),
        ] {
            let args = ["devq", "--hook"].into_iter().map(Into::into);
            let mut response = V::Null;
            let code = cli(
                args,
                || root.path().to_owned(),
                input.as_bytes(),
                |value| {
                    response = value.clone();
                    Ok(0)
                },
            )?;
            assert_eq!(code, 0);
            if denied {
                assert_eq!(response["hookSpecificOutput"]["permissionDecision"], "deny");
            } else {
                assert_eq!(response, json!({}));
            }
        }
        Ok(())
    }

    // Job::run installs process signal handlers and writes to HOME.
    // Exercise the whole timeout path in a child with both locations isolated.
    #[test]
    fn timed_out_job_keeps_its_lock_wait_trace() -> Result<()> {
        const CHILD: &str = "DEVQ_TEST_LOCK_TRACE";
        if env::var_os(CHILD).is_none() {
            let _guard = child::TEST_PROCESS_FDS.write().unwrap();
            let dir = tempfile::tempdir()?;
            let status = std::process::Command::new(env::current_exe()?)
                .args(["--exact", "tests::timed_out_job_keeps_its_lock_wait_trace"])
                .env(CHILD, "1")
                .env("HOME", dir.path())
                .status()
                .expect("start isolated timeout test");
            assert!(status.success());
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let _held = scheduler::try_lock(&base.with_file_name(commands::MACHINE))?.unwrap();
        let policy = Policy::parse(json!({}))?;
        let args = ["/usr/bin/true".to_owned()];
        let job = Job::classify(
            &policy,
            &base,
            &args,
            "other".into(),
            Some("--exclusive"),
            true,
            plugins::Effects::default(),
        )?;
        assert_eq!(
            job.run(&policy, &base, &args, HashMap::new(), Some(100))?,
            124
        );
        let log = fs::read_to_string(&history::log_paths(&base)[0])?;
        let row: V = serde_json::from_str(log.trim())?;
        let span = &row["lock_trace"]["spans"][0];
        assert_eq!(span["waiting"], true);
        assert_eq!(span["scope"], "machine");
        assert_eq!(row["machine_lock_rule"], "explicit");
        assert_eq!(row["queue_timeout"], true);
        Ok(())
    }

    #[test]
    fn unified_jobs_ignore_old_counts_and_keep_locks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("isolated");
        let p = Policy::parse(json!({"workers":3,"light_jobs":1,"heavy_jobs":1,
            "adaptive":{"enabled":true,"max_heavy":2,"history":{"enabled":false}}}))?;

        let inspect = |args: &[String], mode| {
            let job = Job::classify(
                &p,
                &base,
                args,
                commands::classify(args, true),
                mode,
                true,
                plugins::Effects::default(),
            )
            .unwrap();
            job.explain(args, &p)
        };
        let args = ["adb".into(), "devices".into()];
        let query = inspect(&args, None);
        let build = inspect(&["go".into(), "build".into()], None);
        assert_eq!(query["lane"], "pool");
        assert_eq!(build["lane"], "pool");
        assert_eq!(query["worker_ceiling"], build["worker_ceiling"]);
        assert_eq!(query["request_mib"], build["request_mib"]);
        assert_eq!(query["prediction"]["samples"], 0);
        assert_eq!(query["locks"], json!([]));
        assert_eq!(
            inspect(&args, Some("--exclusive"))["locks"],
            json!(["machine"])
        );
        let install = ["adb".into(), "install".into(), "app.apk".into()];
        assert_eq!(
            inspect(&install, Some("--single"))["locks"],
            json!(["android-device"])
        );
        assert_eq!(inspect(&install, Some("--single"))["worker_ceiling"], 1);
        Ok(())
    }
    #[test]
    fn shipped_policies_are_valid() {
        for text in [
            include_str!("../examples/default.json"),
            include_str!("../examples/history.json"),
        ] {
            let p = Policy::parse(serde_json::from_str(text).unwrap()).unwrap();
            let cores = p.adaptive["cores"].as_u64().unwrap() as usize;
            assert_eq!(p.workers, (cores * 85 / 100).max(1));
        }
    }

    #[test]
    fn invalid_config_is_not_silently_disabled() {
        for bad in [
            json!({"workers":false}),
            json!({"adaptive":{"history":{"cold_mib":0}}}),
            json!({"adaptive":{"reduce_at":90}}),
            json!({"adaptive":{"busy_at":-1}}),
            json!({"adaptive":{"history":false}}),
            json!({"workers":0}),
            json!({"adaptive":false}),
        ] {
            assert!(Policy::parse(bad).is_err())
        }
    }
    #[test]
    fn canonical_directory() {
        assert!(lock_path().unwrap().is_absolute());
    }
}
