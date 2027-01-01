//! Untrusted inputs can request more protection. Only the host can grant it.
use crate::plugins;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Shared,
    Exclusive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub min: u32,
    pub max: u32,
    pub mib: u64,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub(super) locks: BTreeMap<String, Access>,
    pub(super) quotas: BTreeMap<String, u32>,
    pub(super) budget: Option<Budget>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) automatic: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pressure: bool,
    pub(super) worker_env: BTreeSet<String>,
}

impl Plan {
    pub(super) fn covers(&self, child: &Self, workers: u32, need: u64) -> bool {
        workers > 0
            && child.budget.as_ref().is_none_or(|b| {
                workers >= b.min
                    && self
                        .budget
                        .as_ref()
                        .is_some_and(|held| held.mib >= b.mib.max(need))
            })
            && (!child.pressure || self.pressure)
            && child
                .locks
                .iter()
                .all(|(k, m)| self.locks.get(k).is_some_and(|held| held >= m))
            && child
                .quotas
                .iter()
                .all(|(name, need)| self.quotas.get(name).is_some_and(|held| held >= need))
    }
    pub(super) fn conflict(&self, other: &Self) -> bool {
        if (self.pressure || other.pressure) && self.budget.is_some() && other.budget.is_some() {
            return true;
        }
        self.locks.iter().any(|(k, a)| {
            other
                .locks
                .get(k)
                .is_some_and(|b| *a == Access::Exclusive || *b == Access::Exclusive)
        })
    }
}

pub(super) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

/// A contributor can only add restrictions. No access to permits, storage or child processes.
#[derive(Default, Clone)]
pub struct Requirements {
    pub(super) plan: Plan,
    pub(super) launch: super::adapters::Launch,
    pub(super) purposes: BTreeMap<(String, String), u32>,
}

impl Requirements {
    pub fn lock(&mut self, key: &str, access: Access) -> Result<()> {
        ensure!(valid_key(key), "invalid resource key");
        let key = if let Some(port) = key
            .strip_prefix("tcp:")
            .or_else(|| key.strip_prefix("udp:"))
        {
            let n = port.parse::<u16>()?;
            ensure!(n > 0, "invalid port");
            format!("{}:{n}", &key[..3])
        } else {
            key.to_owned()
        };
        if key.starts_with("device:") {
            self.insert("devices".into(), Access::Shared);
            // Unresolved device selectors can alias any managed group.
            for (scope, _) in crate::commands::mobile::SCOPES {
                self.insert(format!("mobile:{scope}"), Access::Shared);
            }
        }
        self.insert(key, access);
        Ok(())
    }
    fn insert(&mut self, key: String, access: Access) {
        self.plan
            .locks
            .entry(key)
            .and_modify(|mode| *mode = (*mode).max(access))
            .or_insert(access);
    }
    /// Callers must use the same protection root for overlapping subdirectories.
    pub fn directory(&mut self, root: &Path, access: Access) -> Result<()> {
        let meta = root
            .metadata()
            .context("cannot resolve protected directory")?;
        ensure!(meta.is_dir(), "expected a directory");
        self.lock(&format!("dir:{}:{}", meta.dev(), meta.ino()), access)
    }
    pub fn quota(&mut self, pool: &str, purpose: &str, count: u32) -> Result<()> {
        ensure!(
            valid_key(pool) && valid_key(purpose) && count > 0,
            "invalid quota request"
        );
        let n = self
            .purposes
            .entry((pool.to_owned(), purpose.to_owned()))
            .or_default();
        *n = (*n).max(count);
        Ok(())
    }
    pub fn budget(&mut self, min: u32, max: u32, mib: u64) -> Result<()> {
        ensure!(min > 0 && min <= max && mib > 0, "invalid budget");
        let b = self.plan.budget.get_or_insert(Budget { min, max, mib });
        b.min = b.min.max(min);
        b.max = b.max.min(max);
        b.mib = b.mib.max(mib);
        ensure!(b.min <= b.max, "conflicting worker limits");
        Ok(())
    }
    pub fn worker_limit(&mut self, key: &str) -> Result<()> {
        ensure!(
            key.len() <= 128
                && plugins::valid_worker_key(key)
                && !key.starts_with("DEV_LIMIT_")
                && !key.starts_with("DEVQ_"),
            "invalid or reserved worker variable"
        );
        ensure!(
            self.plan.worker_env.insert(key.to_owned()),
            "multiple writers for worker variable"
        );
        Ok(())
    }
    pub(super) fn finish(mut self, pools: &BTreeMap<String, u32>) -> Result<Plan> {
        // --exclusive serializes lock and quota users. A CPU/memory-only
        // job intentionally stays independent of the machine lock.
        if !self.plan.locks.is_empty() || !self.purposes.is_empty() {
            self.lock("machine", Access::Shared)?;
        }
        for ((pool, _), n) in self.purposes {
            let cap = pools.get(&pool).context("unknown quota pool")?;
            let total = self.plan.quotas.entry(pool).or_default();
            *total = total.checked_add(n).context("quota overflow")?;
            ensure!(*total <= *cap, "quota exceeds pool capacity");
        }
        ensure!(
            self.plan.locks.len() <= 64
                && self.plan.quotas.len() <= 32
                && self.plan.worker_env.len() <= 16,
            "plan too large"
        );
        ensure!(
            self.plan.budget.is_some() || self.plan.worker_env.is_empty(),
            "worker adapter requires budget"
        );
        self.plan.automatic &= self.plan.budget.is_some();
        Ok(self.plan)
    }
}

pub struct Task<'a> {
    pub argv: &'a [String],
    pub cwd: &'a Path,
    pub kind: &'a str,
    pub mode: Option<&'a str>,
    pub explicit: bool,
    pub effects: &'a plugins::Effects,
    pub scopes: &'a [&'static str],
    pub machine_rule: Option<super::MachineRule>,
}

/// Trusted, compiled-in extensions. Change the revision whenever policy data changes.
pub trait Plugin {
    /// Extra v4 rule fields. Providers are compiled into the selected executable.
    fn capabilities(&self) -> &'static [plugins::Capability] {
        &[]
    }
    fn nested_suite(&self, _exe: &str, _args: &[String]) -> bool {
        false
    }
    fn documents(&self) -> &[String] {
        &[]
    }
    fn hook_entry(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn git_dispatch(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn hook_hint(&self, _script: &str) -> Result<Option<&'static str>> {
        Ok(None)
    }
    fn idle_inspector(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn id(&self) -> &'static str;
    fn revision(&self) -> &str;
    fn requirements(&self, _task: &Task<'_>, _out: &mut Requirements) -> Result<()> {
        Ok(())
    }
}

pub(super) fn profile(exe: &Path, extensions: &[&dyn Plugin]) -> Result<String> {
    use std::fmt::Write;
    // Public builds share a stable protocol identity across package upgrades.
    // Compiled distributions additionally pin the actual selected image.
    if !cfg!(feature = "fixtures") && extensions.is_empty() {
        return Ok("stock-v3".into());
    }
    let image = exe.metadata()?;
    let mut key = format!(
        "v1-{}-{}-{}-{}-{}",
        image.dev(),
        image.ino(),
        image.size(),
        image.mtime(),
        image.mtime_nsec()
    );
    ensure!(extensions.len() <= 128, "too many plugins");
    let mut names = BTreeMap::new();
    for p in extensions {
        ensure!(
            valid_key(p.id()) && valid_key(p.revision()),
            "invalid plugin identity"
        );
        ensure!(
            names.insert(p.id(), p.revision()).is_none(),
            "duplicate plugin identity"
        );
    }
    for (name, revision) in names {
        write!(key, "/{name}@{revision}")?;
    }
    Ok(key)
}

pub(super) struct Options<'a> {
    pub args: &'a [String],
    pub timeout: Option<u64>,
    pub preview: bool,
    pub human: bool,
    pub explain: bool,
    pub trace: bool,
    pub mode: Option<&'a str>,
    pub adapter: bool,
    pub explicit: bool,
    pub resources: bool,
    pub request: Requirements,
    pub dirs: Vec<&'a str>,
}

pub(super) fn pool(s: &str) -> Result<(&str, u32)> {
    let (key, n) = s.split_once('=').context("expected pool=count")?;
    let n = n.parse::<u32>()?;
    ensure!(valid_key(key) && n > 0, "invalid pool or count");
    Ok((key, n))
}

impl<'a> Options<'a> {
    pub fn parse(mut args: &'a [String]) -> Result<Self> {
        let mut request = Requirements::default();
        let mut timeout = None;
        let mut dirs = vec![];
        let mut trace = false;
        let mut json = false;
        let explain = args.first().is_some_and(|s| s == "--explain");
        let mut mode = None;
        let mut fixed = false;
        let mut adapter = false;
        let mut resources = false;
        let preview = args
            .first()
            .is_some_and(|s| matches!(s.as_str(), "why" | "--explain"));
        if preview {
            args = &args[1..];
        }
        while let Some((key, rest)) = args.split_first() {
            if !key.starts_with('-') {
                break;
            }
            args = rest;
            match key.as_str() {
                "--" => break,
                "--json" if preview && !json => json = true,
                "--rules" if preview && !trace => trace = true,
                "--max-wait" if timeout.is_none() => {
                    let (value, tail) = args.split_first().context("missing duration")?;
                    args = tail;
                    timeout = Some(crate::parse_max_wait(value)?);
                }
                _ if key.starts_with("--max-wait=") && timeout.is_none() => {
                    timeout = Some(crate::parse_max_wait(&key["--max-wait=".len()..])?);
                }
                "--git-hook" if !preview && !adapter => adapter = true,
                "--exclusive" | "--single" if mode.is_none() => {
                    mode = Some(key.as_str());
                    if key == "--exclusive" {
                        request.lock("machine", Access::Exclusive)?;
                    } else {
                        request.budget(1, 1, 1)?;
                    }
                }
                _ => {
                    resources = true;
                    let (value, tail) = args.split_first().context("missing option value")?;
                    args = tail;
                    match key.as_str() {
                        "--lock" => request.lock(value, Access::Exclusive)?,
                        "--share" => request.lock(value, Access::Shared)?,
                        "--directory" => dirs.push(value.as_str()),
                        "--quota" => {
                            let (pool, n) = pool(value)?;
                            request.quota(pool, "cli", n)?;
                        }
                        "--budget" => {
                            fixed = true;
                            let fields: Vec<_> = value.split(':').collect();
                            let [lo, hi, mib] = fields.as_slice() else {
                                bail!("expected min:max:MiB")
                            };
                            request.budget(lo.parse()?, hi.parse()?, mib.parse()?)?;
                        }
                        _ => bail!("invalid option {key}"),
                    }
                }
            }
        }
        ensure!(!trace || json, "--rules requires why --json");
        request.plan.automatic = !fixed;
        ensure!(!args.is_empty(), "missing command");
        Ok(Self {
            args,
            timeout,
            preview,
            human: preview && !json && !explain && !resources && !crate::output::agent(),
            explain,
            trace,
            mode,
            adapter,
            explicit: resources || mode.is_some() || timeout.is_some(),
            resources,
            request,
            dirs,
        })
    }
}
