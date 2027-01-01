//! Compiled adapters declare obligations. All grants, queue writes and argv
//! changes remain in the host. Launch-only evidence is never persisted.
use super::{plan::Options, Access, Plan, Plugin, Requirements, Task};
use crate::{
    commands::{self, MachineRule},
    plugins,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partition {
    Mobile,
    Web,
    Download,
    Simulator,
    DeviceAgent,
}

impl Partition {
    fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Mobile => &["partition:mobile"],
            Self::Web | Self::Download => &["partition:startup", "partition:web"],
            Self::Simulator | Self::DeviceAgent => &["partition:mobile", "partition:startup"],
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Mobile => "mobile",
            Self::Web => "web",
            Self::Download => "webonly",
            Self::Simulator => "simulator",
            Self::DeviceAgent => "iosagent",
        }
    }
}
#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Launch {
    nested: bool,
    jest: bool,
    worker: Option<&'static str>,
    service: bool,
    pub group: Option<Partition>,
    // Only a lock newly inserted by the download adapter can expire early.
    pub startup_only: Option<&'static str>,
    guards: Vec<PathBuf>,
    builtin: Option<&'static str>,
}
impl Requirements {
    pub fn service(
        &mut self,
        root: Option<&Path>,
        global: bool,
        rule: Option<&'static str>,
    ) -> Result<()> {
        self.launch.service = true;
        if let Some(p) = root {
            self.lock(&commands::worktree_lock(p), Access::Exclusive)?;
        }
        if global || root.is_none() {
            self.lock("machine", Access::Exclusive)?;
        }
        if let Some(id) = rule {
            self.launch.builtin = Some(id);
        }
        self.budget(1, u32::MAX, 128)
    }
    pub fn preload_suite(&mut self) {
        self.launch.nested = true;
    }
    pub fn vitest_limit(&mut self, key: &'static str) -> Result<()> {
        self.worker_limit(key)?;
        self.launch.worker = Some(key);
        Ok(())
    }
    pub fn bind_launcher(&mut self, path: PathBuf) {
        self.launch.guards.push(path);
    }
    pub fn partition(&mut self, group: Partition) -> Result<()> {
        ensure!(
            self.launch.group.replace(group).is_none(),
            "multiple partition owners"
        );
        Ok(())
    }
}
pub fn worktree(argv: &[String], cwd: &Path) -> Option<PathBuf> {
    commands::command_worktree(&argv.join(" "), cwd)
}
pub fn shell_words(text: &str) -> Option<Vec<String>> {
    commands::literal_words(text)
}
pub fn package_script(argv: &[String], declared: impl Fn(&str) -> bool) -> Option<&str> {
    let (manager, tail) = argv.split_first()?;
    match commands::package::locate(manager, tail, declared) {
        commands::package::Invocation::Script(name, []) => Some(name),
        _ => None,
    }
}

#[derive(PartialEq)]
pub(super) struct Prepared {
    pub builtin: commands::requirements::Requirements,
    pub plan: Plan,
    pub kind: String,
    pub effects: plugins::Effects,
    pub launch: Launch,
    pub direct_debug: bool,
    pub trace: Option<Value>,
}
impl Prepared {
    pub fn prepare(
        &self,
        argv: &[String],
        workers: u32,
        env: &mut HashMap<String, String>,
    ) -> Vec<String> {
        for key in &self.plan.worker_env {
            let raw = env.get(key).map_or("", |v| v.trim());
            if self.launch.worker == Some(key) {
                let ceiling = commands::limits::vitest_workers(env, workers as usize);
                if raw.is_empty() {
                    env.insert(key.clone(), ceiling.to_string());
                } else if raw.bytes().all(|b| b.is_ascii_digit()) {
                    let n = raw.parse::<usize>().unwrap_or(usize::MAX);
                    if n > 0 {
                        let bounded = ceiling.min(n).to_string();
                        env.insert(key.clone(), bounded.clone());
                        env.insert("VITEST_MAX_FORKS".into(), bounded);
                    }
                }
            } else {
                let n = raw
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .unwrap_or(workers);
                env.insert(key.clone(), n.min(workers).to_string());
            }
        }
        env.insert("DEVQ_WORKERS".into(), workers.to_string());
        if self.launch.nested || self.launch.jest {
            commands::limits::ensure_jest_preload(env);
        }
        commands::apply_grant(argv, env, workers as usize, &self.kind)
    }
}
impl Options<'_> {
    pub(super) fn build(
        &self,
        extensions: &[&dyn Plugin],
        pools: &BTreeMap<String, u32>,
        registry: &plugins::Registry,
    ) -> Result<Prepared> {
        let args = self.args;
        let cwd = std::env::current_dir()?;
        let kind = commands::classify_with(args, true, extensions);
        ensure!(
            !self.adapter || matches!(kind.as_str(), "git-pre-commit" | "git-pre-push"),
            "invalid Git hook"
        );
        let mode = if self.adapter {
            Some("--exclusive")
        } else {
            self.mode
        };
        let effects = commands::evaluate(registry, args, &cwd, self.trace);
        let mut req = self.request.clone();
        for dir in &self.dirs {
            req.directory(Path::new(dir), Access::Exclusive)?;
        }
        let builtin =
            commands::requirements::resolve(args, &kind, mode, &cwd, &effects, self.trace);
        let mut scopes = builtin
            .locks
            .names
            .iter()
            .map(|k| commands::lock_scope(k))
            .collect::<Vec<_>>();
        let task = Task {
            argv: args,
            cwd: &cwd,
            kind: &kind,
            mode,
            explicit: self.explicit || self.adapter,
            effects: &effects,
            scopes: &scopes,
            machine_rule: builtin.locks.machine_rule,
        };
        for p in extensions {
            p.requirements(&task, &mut req)?;
        }
        for key in &effects.worker_env {
            if !req.plan.worker_env.contains(key) {
                req.worker_limit(key)?;
            }
        }
        if let Some(max) = effects.max_workers {
            req.budget(1, max as u32, 1)?;
        }
        // An additional lock or quota cannot turn an automatically budgeted
        // command into a resource-only invocation.
        let default_budget =
            req.plan.locks.is_empty() && req.purposes.is_empty() && req.plan.budget.is_none();
        for request in &effects.requests {
            request.apply(&mut req)?;
        }
        // Decide before adding default device requirements. Bypassing those
        // is safe only if the caller and every plugin left the request empty.
        let direct_debug = kind == commands::mobile::DEBUG
            && !self.adapter
            && !self.resources
            && self.mode.is_none()
            && !effects.hook
            && req.plan.locks.is_empty()
            && req.plan.worker_env.is_empty()
            && req.plan.budget.is_none()
            && req.purposes.is_empty()
            && req.launch == Launch::default();
        let group = req.launch.group;
        if let Some(g) = group {
            ensure!(
                !self.explicit
                    && !self.adapter
                    && matches!((g,task.machine_rule),
                (Partition::Mobile|Partition::Web,Some(MachineRule::SharedService)) |
                (Partition::Download,Some(MachineRule::Browser)) |
                (Partition::DeviceAgent,Some(MachineRule::Device)) |
                (Partition::Simulator,None) if g!=Partition::Simulator || scopes==["ios-simulator"]),
                "ineligible lock partition"
            );
            for &key in g.keys() {
                // CLI and plugin requests are already in the plan. Never
                // transfer their ownership to the phase sampler, even shared.
                if g == Partition::Download
                    && key == "partition:startup"
                    && !req.plan.locks.contains_key(key)
                {
                    req.launch.startup_only = Some(key);
                }
                req.lock(
                    key,
                    if g == Partition::Simulator {
                        Access::Shared
                    } else {
                        Access::Exclusive
                    },
                )?;
            }
        }
        for key in &builtin.locks.names {
            if key == commands::MACHINE {
                if group.is_none() {
                    req.lock("machine", Access::Exclusive)?;
                }
            } else if key == commands::BROWSER || commands::mobile::scope(key).is_some() {
                if let Some(scope) = commands::mobile::scope(key) {
                    req.lock("devices", Access::Shared)?;
                    req.lock(&format!("mobile:{scope}"), Access::Exclusive)?;
                }
                if group.is_none() {
                    for k in ["partition:mobile", "partition:startup", "partition:web"] {
                        req.lock(k, Access::Shared)?;
                    }
                }
            } else {
                req.lock(key, Access::Exclusive)?;
            }
        }
        req.launch.jest = commands::history_runner(
            args,
            &kind,
            builtin.shared_service_match || req.launch.service,
        )
        .as_deref()
            == Some("jest");
        req.plan.pressure =
            commands::scripts::inspect(&cwd, args) == Some(commands::scripts::Work::Pressure);
        if kind != "other"
            || req.plan.pressure
            || self.mode == Some("--exclusive")
            || builtin.shared_service_match
            || !builtin.locks.names.is_empty()
            || default_budget
        {
            req.budget(1, u32::MAX, 128)?;
        }
        if !req.plan.worker_env.is_empty() && req.plan.budget.is_none() {
            req.budget(1, u32::MAX, 128)?;
        }
        let launch = std::mem::take(&mut req.launch);
        let plan = req.finish(pools)?;
        let trace = if self.preview && (self.trace || self.human || self.explain || !self.resources)
        {
            if plan
                .locks
                .keys()
                .any(|s| s.starts_with("dev-limit-worktree-"))
                && !scopes.contains(&"worktree")
            {
                scopes.insert(0, "worktree");
            }
            if plan.locks.get("machine") == Some(&Access::Exclusive) && !scopes.contains(&"machine")
            {
                scopes.push("machine");
            }
            let mut resources = serde_json::to_value(&builtin.causes)?;
            if let Some(g) = group.filter(|_| {
                plan.locks.get("machine") != Some(&Access::Exclusive) && scopes.contains(&"machine")
            }) {
                scopes.retain(|&s| s != "machine");
                scopes.extend_from_slice(g.keys());
                let mut actual = vec![];
                for cause in resources.as_array().expect("serialized list of causes") {
                    if cause["result"] == "machine" {
                        actual.extend(
                            g.keys()
                                .iter()
                                .map(|key| json!({"rule":cause["rule"],"result":key})),
                        );
                    } else {
                        actual.push(cause.clone());
                    }
                }
                resources = Value::Array(actual);
            }
            if launch.nested || launch.builtin.is_some() {
                let rule = if launch.nested {
                    "nested-suite"
                } else {
                    "shared-service"
                };
                resources = Value::Array(
                    scopes
                        .iter()
                        .map(|s| json!({"rule":rule,"result":s}))
                        .collect(),
                );
            }
            let mut view = json!({"locks":scopes,"kind":kind,"tool":commands::tool_family(args),"lane":"pool","plan":plan,
                "rule_trace":{"resources":resources}});
            if let Some(sources) = &effects.sources {
                view["rule_trace"]["sources"] = json!(sources);
                view["rule_trace"]["version"] = json!(1);
            }
            if let Some(id) = launch.builtin {
                view["rule_trace"]["builtin"] = json!(id);
            }
            if let Some(g) = group {
                view["machine_group"] = json!(g.name());
            }
            if let Some(r) = commands::history_runner(
                args,
                &kind,
                builtin.shared_service_match || launch.service,
            ) {
                view["history_runner"] = json!(r);
            }
            Some(view)
        } else {
            None
        };
        Ok(Prepared {
            builtin,
            plan,
            kind,
            effects,
            launch,
            direct_debug,
            trace,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Download(bool);
    impl Plugin for Download {
        fn id(&self) -> &'static str {
            "download"
        }
        fn revision(&self) -> &str {
            "1"
        }
        fn requirements(&self, _: &Task<'_>, out: &mut Requirements) -> Result<()> {
            if self.0 {
                out.lock("partition:startup", Access::Exclusive)?;
            }
            out.partition(Partition::Download)
        }
    }

    #[test]
    fn interactive_debug_respects_compiled_requirements() {
        struct Guard;
        impl Plugin for Guard {
            fn id(&self) -> &'static str {
                "guard"
            }
            fn revision(&self) -> &str {
                "1"
            }
            fn requirements(&self, _: &Task<'_>, out: &mut Requirements) -> Result<()> {
                out.lock("console", Access::Exclusive)
            }
        }
        let args = ["--", "adb", "logcat"].map(String::from);
        let opts = Options::parse(&args).unwrap();
        let pools = BTreeMap::new();
        let registry = plugins::Registry::default();
        assert!(opts.build(&[], &pools, &registry).unwrap().direct_debug);
        let guarded = opts.build(&[&Guard], &pools, &registry).unwrap();
        assert!(!guarded.direct_debug);
        assert_eq!(guarded.plan.locks["console"], Access::Exclusive);
    }

    #[test]
    fn download_may_only_drop_its_own_startup_lock() {
        let registry = plugins::Registry::default();
        let pools = BTreeMap::new();
        let args = ["why", "--json", "--rules", "--", "playwright", "install"].map(String::from);
        let options = Options::parse(&args).unwrap();
        for other in [false, true] {
            let launch = options
                .build(&[&Download(other)], &pools, &registry)
                .unwrap();
            assert_eq!(
                launch.launch.startup_only,
                (!other).then_some("partition:startup")
            );
            let view = launch.trace.unwrap();
            assert_eq!(view["locks"], json!(["partition:startup", "partition:web"]));
            assert!(view["rule_trace"]["resources"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["result"] != "machine"));
        }
        let explicit =
            ["--lock", "partition:startup", "--", "playwright", "install"].map(String::from);
        let options = Options::parse(&explicit).unwrap();
        let direct = options.build(&[], &pools, &registry).unwrap();
        assert_eq!(direct.plan.locks["partition:startup"], Access::Exclusive);
        assert_eq!(direct.launch.startup_only, None);
        assert!(options
            .build(&[&Download(false)], &pools, &registry)
            .is_err());
    }

    #[test]
    fn nested_budget_must_fit_the_grant_and_inherited_worker_cap() {
        let request = |min, mib| {
            let mut req = Requirements::default();
            req.budget(min, 8, mib).unwrap();
            req.finish(&BTreeMap::new()).unwrap()
        };
        let parent = request(1, 512);
        assert!(parent.covers(&request(2, 512), 2, 512));
        assert!(!parent.covers(&request(3, 256), 2, 256));
        assert!(!parent.covers(&request(1, 513), 2, 0));
        assert!(!parent.covers(&request(1, 128), 2, 1024));
    }

    #[test]
    fn nested_extensions_cannot_borrow_another_jobs_quota() {
        let pools = BTreeMap::from([("browser".into(), 3), ("test".into(), 1)]);
        let request = |pool: &str, n| {
            let mut req = Requirements::default();
            req.quota(pool, "suite", n).unwrap();
            req.finish(&pools).unwrap()
        };
        let parent = request("browser", 2);
        assert!(parent.covers(&request("browser", 1), 1, 0));
        assert!(!parent.covers(&request("browser", 3), 1, 0));
        assert!(!parent.covers(&request("test", 1), 1, 0));
    }
}
