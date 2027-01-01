//! In-process admission with a shared user-level resource table. Installing a
//! profile selects this path for every invocation of the participating binaries.
mod adapters;
mod admit;
mod display;
mod estimate;
mod phase;
mod timing;
pub use crate::{
    commands::MachineRule,
    history::profile_key,
    plugins::{Capability, Effect, Effects, Lock, Matcher, Quota, Request},
};
pub use adapters::{package_script, shell_words, worktree, Partition};
mod plan;
use crate::plugins::Catalog;
use plan::Plan;
mod state;

use crate::{
    argv, child, commands, emit, monotonic,
    scheduler::{QueueTimeout, Wait},
};
use anyhow::{ensure, Context, Result};
pub use plan::{Access, Budget, Plugin, Requirements, Task};
use std::{
    collections::HashMap,
    env,
    os::unix::{
        fs::MetadataExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
};

fn target(name: &str) -> Option<(PathBuf, u64, u64)> {
    let name = argv::encode(name);
    let identify = |path: PathBuf| {
        let m = path.metadata().ok()?;
        (m.is_file() && commands::executable_access(&path)).then_some((path, m.dev(), m.ino()))
    };
    if Path::new(&name).components().count() > 1 {
        return identify(name.into_owned().into());
    }
    env::split_paths(&child::search_path()).find_map(|dir| identify(dir.join(&name)))
}

fn git_route(args: &[String], plugins: &[&dyn Plugin]) -> Option<&'static str> {
    let op = commands::git_operation(args)?;
    if !matches!(args[op].as_str(), "commit" | "push") {
        return commands::git_route(args).map(|_| "git-direct");
    }
    let dispatcher = plugins.iter().find_map(|p| p.git_dispatch())?;
    let mut query = args[..op].to_vec();
    query.extend([
        "rev-parse".into(),
        "--path-format=absolute".into(),
        "--git-path".into(),
        format!("hooks/pre-{}", args[op]),
    ]);
    let bytes = child::capture(&query, 3, None).ok()?;
    let hook = Path::new(std::str::from_utf8(&bytes).ok()?.trim_end_matches('\n'));
    if !commands::executable_file(hook) {
        return None;
    }
    let a = hook.metadata().ok()?;
    let b = dispatcher.metadata().ok()?;
    (a.dev() == b.dev() && a.ino() == b.ino()).then_some("git-hook-managed")
}
fn frozen(extensions: &[&dyn Plugin], catalog: &Catalog) -> Result<crate::plugins::Registry> {
    crate::plugins::compiled(
        extensions
            .iter()
            .flat_map(|p| p.documents().iter().map(String::as_bytes)),
        catalog,
    )
}

fn registry(extensions: &[&dyn Plugin], catalog: &Catalog) -> Result<crate::plugins::Registry> {
    if extensions.is_empty() {
        return crate::plugins::load(&crate::home().join(".config/devq/plugins.d"), catalog);
    }
    #[cfg(feature = "fixtures")]
    {
        let dir = crate::home().join(".config/devq/plugins.d");
        if dir.try_exists()? {
            return crate::plugins::load(&dir, catalog);
        }
    }
    frozen(extensions, catalog)
}

fn invoke(root: &Path, extensions: &[&dyn Plugin], args: &[String]) -> Result<i32> {
    let exe = env::current_exe()?;
    let profile = plan::profile(&exe, extensions)?;
    let catalog = Catalog::new(extensions)?;
    if let [cmd, tail @ ..] = args {
        if cmd == "profile" {
            frozen(extensions, &catalog)?;
            return state::configure(root, profile, tail);
        }
    }
    if extensions.is_empty() && !cfg!(feature = "fixtures") && !root.try_exists()? {
        state::initialize(root, profile.clone(), Default::default(), true)?;
    }
    if args == ["--hook"] {
        state::Store::verify_header(root, &profile)?;
        use std::io::Read;
        let mut input = Vec::with_capacity(1024);
        std::io::stdin().lock().read_to_end(&mut input)?;
        let payload = serde_json::from_slice(&input).unwrap_or(serde_json::Value::Null);
        return emit(&crate::clients::inspect(
            &payload,
            &registry(extensions, &catalog)?,
            &extensions
                .iter()
                .find_map(|p| p.hook_entry())
                .unwrap_or_else(|| PathBuf::from("devq")),
            extensions,
        ));
    }
    let store = state::Store::open(root)?;
    let initial = store.read()?;
    initial.verify(&profile)?;
    if args.is_empty() || matches!(args[0].as_str(), "status" | "--status") {
        let flags = args.get(1..).unwrap_or_default();
        if flags == ["--brief", "--json"] {
            return emit(&initial.snapshot());
        }
        return display::show(root, &store, &profile, flags);
    }
    if let [name, tail @ ..] = args {
        match name.as_str() {
            "init" | "doctor" => return crate::setup::run(args, &crate::home(), &catalog),
            "plugins"
                if tail
                    .first()
                    .is_some_and(|s| matches!(s.as_str(), "check" | "capabilities")) =>
            {
                return crate::inspect_plugins(tail, &catalog, None, crate::home, emit)
            }
            "plugins" => {
                return crate::inspect_plugins(
                    tail,
                    &catalog,
                    Some(&registry(extensions, &catalog)?),
                    crate::home,
                    emit,
                )
            }
            _ => {}
        }
    }
    if args == ["--show-policy"] {
        let policy = crate::Policy::load()?;
        let (_, sample) = crate::host::sample(None, || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            Ok(())
        })?;
        return emit(
            &serde_json::json!({"scheduler":"foreground","workers":policy.workers,
            "adaptive":policy.adaptive,"sample":sample,"available_mib":crate::host::vm_snapshot().map(|s|s.0),
            "lock_file":root.join("gate"),"timing_logs":crate::history::log_paths(root),
            "pools":initial.pools,"generation":initial.generation,
            "policy_revisions":extensions.iter().map(|p| (p.id(), p.revision())).collect::<std::collections::BTreeMap<_,_>>()}),
        );
    }
    if args == ["--queue-status"] {
        let last = crate::history::latest_review(&crate::history::log_paths(root));
        return emit(&if last.is_null() {
            serde_json::json!({"not_run":true})
        } else {
            last
        });
    }
    if args == ["--queue-review"] {
        let paths = crate::history::log_paths(root);
        return emit(&crate::history::review_queue(
            &paths,
            &crate::Policy::load()?.cfg,
        )?);
    }
    if args == ["--idle-check"] {
        let path = extensions
            .iter()
            .find_map(|p| p.idle_inspector())
            .context("idle inspector unavailable")?;
        return Ok(child::exec(
            &[path.to_string_lossy().into_owned()],
            &HashMap::new(),
        ));
    }
    let opts = plan::Options::parse(args)?;
    let direct = |kind: &str, reason: &str| {
        let mut view = serde_json::json!({"kind":kind,"lane":"direct","reason":reason,"locks":[]});
        if opts.trace {
            view["rule_trace"] =
                serde_json::json!({"version":1,"sources":[],"resources":[],"route":reason});
        }
        crate::status::decision(&view, opts.human)
    };
    // The managed hook submits its own check. Wrapping its Git parent in
    // a legacy mode would deadlock the hook. Never bypass explicit resources.
    if !opts.adapter && !opts.resources {
        if let Some(route) = git_route(opts.args, extensions)
            .filter(|r| opts.mode.is_none() || *r == "git-hook-managed")
        {
            if opts.preview {
                return direct("git", route);
            }
            return Ok(child::exec(opts.args, &HashMap::new()));
        }
    }
    let wait = Wait::new(monotonic(), opts.timeout);
    let registry = registry(extensions, &catalog)?;
    let prepared = opts.build(extensions, &initial.pools, &registry)?;
    if prepared.direct_debug {
        if opts.preview {
            return direct(&prepared.kind, "interactive-debug");
        }
        return Ok(child::exec(opts.args, &HashMap::new()));
    }
    let plan = &prepared.plan;
    let estimate = plan
        .budget
        .as_ref()
        .map(|_| estimate::Estimate::new(root, &opts, &prepared))
        .transpose()?;
    if opts.preview {
        if let Some(view) = prepared.trace {
            if let Some(e) = &estimate {
                return e.preview(&opts, view);
            }
            return emit(&view);
        }
        return emit(&serde_json::to_value(plan)?);
    }
    let env_map = || {
        env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect::<HashMap<_, _>>()
    };
    // A Git fast path cannot skip a lock, quota or budget from a rule.
    if opts.adapter && !opts.explicit && prepared.effects.requests.is_empty() {
        for plugin in extensions {
            if let Some(hint) = plugin.hook_hint(&opts.args[0])? {
                eprintln!(
                    "devq: {} {hint}, running original hook directly",
                    prepared.kind
                );
                let mut vars = env_map();
                vars.insert("DEV_LIMIT_GIT_HINT".into(), "1".into());
                let cmd = prepared.prepare(opts.args, 1, &mut vars);
                return Ok(child::exec(&cmd, &vars));
            }
        }
    }
    if let Some(parent) = env::var_os("DEVQ_FOREGROUND") {
        let ticket = parent.to_str().and_then(|v| v.parse::<u64>().ok());
        let row = initial
            .active
            .iter()
            .find(|e| Some(e.id) == ticket && e.owner.ancestor())
            .context("invalid nested foreground owner")?;
        // A child may consume its parent's grant but cannot wait for upgrades.
        let limit = row
            .workers
            .min(estimate.as_ref().map_or(u32::MAX, |e| e.ceiling));
        ensure!(
            !opts.resources
                && row
                    .plan
                    .covers(plan, limit, estimate.as_ref().map_or(0, |e| e.need)),
            "nested task requires resources outside the parent grant"
        );
        let mut vars = env_map();
        let command = prepared.prepare(opts.args, limit, &mut vars);
        return Ok(child::exec(&command, &vars));
    }
    child::install_handlers()?;
    let mut timing = timing::Timing::new(estimate.as_ref(), wait, opts.timeout);
    let outcome: Result<i32> = (|| {
        let Some(binary) = target(&opts.args[0]) else {
            let code = child::preflight(&opts.args[0]).unwrap_or(126);
            timing.row["preflight"] = serde_json::json!(code);
            return Ok(code);
        };
        let permit = admit::acquire(
            &store,
            &initial,
            plan,
            opts.args,
            wait,
            estimate.as_ref(),
            &mut timing,
        )?;
        let before = crate::platform::child_usage();
        let launch = (|| -> Result<_> {
            ensure!(
                target(&opts.args[0]).as_ref() == Some(&binary),
                "executable changed while waiting"
            );
            if !opts.dirs.is_empty()
                || !extensions.is_empty()
                || !registry.is_empty()
                || plan.budget.is_some()
            {
                ensure!(
                    opts.build(extensions, &initial.pools, &registry)? == prepared,
                    "plan changed while waiting"
                );
            }
            let mut vars = HashMap::new();
            let mut args = if permit.workers > 0 {
                vars = env_map();
                vars.insert("DEV_LIMIT_ACTIVE".into(), "1".into());
                vars.insert("DEV_LIMIT_LANE".into(), "pool".into());
                prepared.prepare(opts.args, permit.workers, &mut vars)
            } else {
                opts.args.to_vec()
            };
            vars.insert("DEVQ_FOREGROUND".into(), permit.id.to_string());
            args[0] = argv::decode(binary.0.into_os_string());
            let mut cmd = child::command(&args, &vars);
            // Pin the executable path without changing the program's invocation name.
            cmd.arg0(argv::encode(&opts.args[0]));
            let _receipt = store.arm(permit.id, &mut cmd)?;
            wait.check()?;
            Ok(cmd.spawn())
        })();
        let mut child = match launch {
            Err(e) => {
                permit.finish(&store)?;
                return Err(e);
            }
            Ok(Err(e)) => {
                permit.finish(&store)?;
                let code = child::spawn_error(e);
                timing.row["preflight"] = serde_json::json!(code);
                return Ok(code);
            }
            Ok(Ok(p)) => p,
        };
        timing.start = Some(wait.elapsed_ms());
        let began = monotonic();
        child::track(child.id());
        // If binding fails, keep the pre-spawn claim. We still own and reap
        // the child; an interrupted owner leaves the record quarantined.
        if let Ok(id) = state::Owner::read(child.id()) {
            if let Err(e) = permit.bind(&store, id) {
                eprintln!("devq: child identity unavailable: {e}");
            }
        }
        let mut usage = phase::Phase::default();
        usage.samples = crate::child::sampling::Samples::new(plan.automatic);
        let exit = phase::wait(
            &mut child,
            &store,
            &permit,
            plan,
            prepared.launch.startup_only,
            &mut usage,
            estimate.as_ref().map_or(&[], |e| e.phases.as_slice()),
        );
        child::untrack();
        let status = exit.context("child exit not confirmed, retaining resources")?;
        // Releasing a permit may wait on another writer. Keep that delay
        // out of child runtime and utilization forecasts.
        let measurement = plan.budget.as_ref().map(|_| {
            timing.end = Some(wait.elapsed_ms());
            (
                (monotonic() - began).max(0.001),
                crate::platform::child_usage(),
            )
        });
        permit.finish(&store)?;
        if let Some((elapsed, after)) = measurement {
            let peak = usage.close(elapsed, before.peak_mib, after.peak_mib);
            if peak > 0 {
                timing.row["peak_mib"] = serde_json::json!(peak);
            }
            usage.samples.finish(
                &mut timing.row,
                (after.seconds - before.seconds).max(0.),
                elapsed,
            );
        }
        if let Some(sig) = status.signal() {
            timing.row["signal"] = serde_json::json!(sig);
        }
        Ok(status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
    })();
    let signal = child::received();
    let timeout = outcome.as_ref().is_err_and(|e| e.is::<QueueTimeout>());
    let code = if let Some(sig) = signal {
        128 + sig
    } else if timeout {
        124
    } else {
        *outcome.as_ref().unwrap_or(&64)
    };
    if estimate.is_some() {
        timing.finish(root, wait, code, timeout, signal);
    }
    if timeout {
        eprintln!(
            "devq: queue timeout, command not started, waited={}ms",
            wait.elapsed_ms()
        );
    }
    if timeout || signal.is_some() {
        Ok(code)
    } else {
        outcome
    }
}

pub(crate) fn dispatch(extensions: &[&dyn Plugin]) -> Result<i32> {
    let root = state::directory()?;
    let mut argv = env::args_os();
    let wrapper = argv
        .next()
        .is_some_and(|name| Path::new(&name).ends_with("dev-limit"));
    let mut args: Vec<_> = argv.map(argv::decode).collect();
    if wrapper {
        ensure!(!args.is_empty(), "dev-limit requires a command");
        // A command wrapper must never turn a child name into a configuration write.
        if !args[0].starts_with('-') {
            args.insert(0, "--".into());
        }
    }
    if args == ["--version"] || args == ["-V"] {
        println!("devq {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if args == ["--help"] || args == ["-h"] || args == ["help"] {
        println!("devq help | init [--dry-run] | doctor | plugins [capabilities | check DIR] [--json]  (v4 JSON)\ndevq --show-policy | --queue-review | --queue-status | --version\ndevq profile init|switch [--pool NAME=N]...\ndevq [why [--json [--rules]]] [--single|--exclusive] [--lock KEY] [--share KEY] [--directory PATH] [--quota NAME=N] [--budget MIN:MAX:MiB] [--max-wait DURATION] -- COMMAND [ARGS...]\ndevq status [--once|--watch|--brief] [--json]");
        return Ok(0);
    }
    invoke(&root, extensions, &args)
}
