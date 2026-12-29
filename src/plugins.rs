//! User-installed declarative scheduling rules. A repository can supply a
//! marker file, but never supplies executable code or a plugin definition.
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::LazyLock,
};

const MAX_BYTES: u64 = 64 * 1024;

#[cfg(any(test, feature = "fixtures"))]
pub(crate) mod proposal;

fn valid_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$").unwrap());
    NAME.is_match(name)
}

fn valid_marker(marker: &str) -> bool {
    !marker.contains(['\\', '\0']) && marker.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

#[derive(Default)]
pub struct Registry(Vec<Plugin>);

#[derive(Default)]
pub struct Effects {
    pub names: Vec<String>,
    pub max_workers: Option<usize>,
    pub worker_env: Vec<String>,
    pub hook: bool,
    pub isolated_ports: bool,
    pub port_markers: Vec<String>,
    /// Present only for an explicit rule explanation, never in timing records.
    pub sources: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plugin {
    version: u32,
    name: String,
    #[serde(default = "enabled")]
    enabled: bool,
    rules: Vec<Rule>,
}

fn enabled() -> bool {
    true
}

// Missing fields are optional. An explicit null is a malformed value, not
// permission to silently drop a selection condition and match more commands.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(default, deserialize_with = "present")]
    command: Option<String>,
    #[serde(default)]
    args_prefix: Vec<String>,
    #[serde(default, deserialize_with = "present")]
    marker: Option<String>,
    #[serde(default, deserialize_with = "present")]
    max_workers: Option<usize>,
    #[serde(default)]
    worker_env: Vec<String>,
    #[serde(default)]
    hook: bool,
    #[serde(default)]
    isolated_ports: bool,
}

impl Rule {
    fn validate(&self) -> Result<()> {
        static WORKER_KEY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"^(?:[A-Z][A-Z0-9]*_)*(?:WORKERS(?:_OVERRIDE)?|WORKER_COUNT|MAX_THREADS|MAX_FORKS|CONCURRENCY|BUILD_JOBS)$",
            )
            .unwrap()
        });
        ensure!(
            self.command.is_some() || self.marker.is_some() || !self.args_prefix.is_empty(),
            "a command, args_prefix or marker is required"
        );
        ensure!(
            self.max_workers.is_some()
                || !self.worker_env.is_empty()
                || self.hook
                || self.isolated_ports,
            "rule has no scheduling effect"
        );
        if let Some(cmd) = &self.command {
            ensure!(
                !matches!(cmd.as_str(), "" | "." | "..")
                    && !cmd.contains(['/', '\\'])
                    && !cmd.chars().any(char::is_control),
                "command must be a basename"
            );
        }
        ensure!(
            self.args_prefix.iter().all(|arg| !arg.contains('\0')),
            "args_prefix contains a NUL byte"
        );
        if let Some(marker) = &self.marker {
            ensure!(
                valid_marker(marker),
                "marker must be a relative file below the worktree root"
            );
        }
        if self.hook {
            ensure!(
                self.command
                    .as_deref()
                    .is_some_and(|cmd| !matches!(cmd, "devq" | "dev-limit")),
                "hook requires a command other than devq or dev-limit"
            );
        }
        ensure!(
            !self.isolated_ports || self.marker.is_some(),
            "isolated_ports requires a marker"
        );
        if let Some(max) = self.max_workers {
            ensure!(
                (1..=i32::MAX as usize).contains(&max),
                "invalid max_workers"
            );
        }
        for key in &self.worker_env {
            ensure!(
                key.len() <= 128
                    && WORKER_KEY.is_match(key)
                    && !key.starts_with("DEV_LIMIT_")
                    && !key.starts_with("DEVQ_"),
                "invalid worker_env variable {key:?}"
            );
        }
        Ok(())
    }

    fn matches(&self, program: &str, rest: &[String], root: Option<&Path>) -> bool {
        self.command.as_deref().is_none_or(|s| s == program)
            && rest.starts_with(&self.args_prefix)
            && self
                .marker
                .as_ref()
                .is_none_or(|marker| root.is_some_and(|dir| marker_present(dir, marker)))
    }
}

// Reject both file and directory symlinks: the marker must refer to this
// checkout, even when a path component points to another checkout.
pub(crate) fn marker_present(root: &Path, marker: &str) -> bool {
    let mut path = root.to_owned();
    for part in marker.split('/') {
        path.push(part);
        if path.is_symlink() {
            return false;
        }
    }
    path.is_file()
}

pub(crate) fn read_document(path: &Path) -> Result<Vec<u8>> {
    // Refuse symbolic links and avoid blocking on named pipes.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "expected a regular file");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "plugin exceeds 64 KiB");
    Ok(bytes)
}

fn read_plugin(path: &Path) -> Result<Plugin> {
    let plugin: Plugin = serde_json::from_slice(&read_document(path)?)?;
    ensure!(plugin.version == 1, "unsupported plugin version");
    ensure!(valid_name(&plugin.name), "invalid plugin name");
    ensure!(!plugin.rules.is_empty(), "empty rules");
    for (index, rule) in plugin.rules.iter().enumerate() {
        rule.validate()
            .with_context(|| format!("rule {}", index + 1))?;
    }
    Ok(plugin)
}

pub fn load(dir: &Path) -> Result<Registry> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Registry::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort_unstable();
    let mut names = HashSet::new();
    let mut plugins = Vec::new();
    for path in paths {
        let plugin = read_plugin(&path).with_context(|| format!("load {}", path.display()))?;
        ensure!(
            names.insert(plugin.name.clone()),
            "duplicate plugin name {:?} in {}",
            plugin.name,
            path.display()
        );
        plugins.push(plugin);
    }
    Ok(Registry(plugins))
}

impl Registry {
    pub fn is_empty(&self) -> bool {
        !self.0.iter().any(|plugin| plugin.enabled)
    }

    pub fn describe(&self) -> Value {
        self.0
            .iter()
            .map(|p| json!({"name": p.name, "enabled": p.enabled, "rules": p.rules.len()}))
            .collect()
    }

    pub fn matches(&self, args: &[String], root: Option<&Path>) -> Effects {
        self.evaluate(args, root, false)
    }

    pub fn evaluate(&self, args: &[String], root: Option<&Path>, trace: bool) -> Effects {
        let mut effects = Effects {
            sources: trace.then(Vec::new),
            ..Default::default()
        };
        let Some((program, rest)) = args.split_first() else {
            return effects;
        };
        let Some(command) = Path::new(program).file_name().and_then(|s| s.to_str()) else {
            return effects;
        };
        let mut seen = HashSet::new();
        for plugin in self.0.iter().filter(|p| p.enabled) {
            let mut matched = false;
            for (index, rule) in plugin.rules.iter().enumerate() {
                if !rule.matches(command, rest, root) {
                    continue;
                }
                matched = true;
                if let Some(sources) = &mut effects.sources {
                    let fields: Vec<_> = [
                        ("max_workers", rule.max_workers.is_some()),
                        ("worker_env", !rule.worker_env.is_empty()),
                        ("hook", rule.hook),
                        ("isolated_ports", rule.isolated_ports),
                    ]
                    .into_iter()
                    .filter_map(|(key, on)| on.then_some(key))
                    .collect();
                    sources.push(json!({"plugin":plugin.name,"rule":index+1,"effects":fields}));
                }
                if let Some(cap) = rule.max_workers {
                    effects.max_workers = Some(cap.min(effects.max_workers.unwrap_or(cap)));
                }
                for key in &rule.worker_env {
                    if seen.insert(key) {
                        effects.worker_env.push(key.clone());
                    }
                }
                effects.hook |= rule.hook;
                if rule.isolated_ports {
                    effects.isolated_ports = true;
                    effects.port_markers.push(rule.marker.clone().unwrap());
                }
            }
            if matched {
                effects.names.push(plugin.name.clone());
            }
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn plugin(name: &str, rule: Value) -> Value {
        json!({"version":1,"name":name,"rules":[rule]})
    }

    #[test]
    fn sorted_rules_intersect_selectors_and_merge_conservatively() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert!(load(&root.join("missing")).unwrap().is_empty());
        fs::write(root.join("README.md"), "ignored").unwrap();
        fs::write(root.join("package.json.marker"), "").unwrap();
        let mut off = plugin("off", json!({"command":"worker","max_workers":1}));
        off["enabled"] = json!(false);
        fs::write(root.join("20-off.json"), off.to_string()).unwrap();
        assert!(load(root).unwrap().is_empty());
        let mut base = plugin(
            "z",
            json!({
                "command":"worker","args_prefix":["test"],"marker":"package.json.marker",
                "max_workers":2,"worker_env":["TEST_WORKERS_OVERRIDE"],"hook":true,"isolated_ports":true
            }),
        );
        base["rules"].as_array_mut().unwrap().push(json!({
            "command":"worker","marker":"package.json.marker","args_prefix":["test"],"max_workers":4
        }));
        fs::write(root.join("10-z.json"), base.to_string()).unwrap();
        fs::write(root.join("30-a.json"), plugin("a", json!({
            "args_prefix":["test"],"max_workers":3,"worker_env":["TEST_WORKERS_OVERRIDE","MAX_WORKERS"]
        })).to_string()).unwrap();
        let reg = load(root).unwrap();
        assert!(!reg.is_empty());
        assert_eq!(
            reg.describe(),
            json!([
                {"name":"z","enabled":true,"rules":2},
                {"name":"off","enabled":false,"rules":1},
                {"name":"a","enabled":true,"rules":1}
            ])
        );
        let args = ["/bin/worker", "test", "--verbose"].map(String::from);
        let matched = reg.matches(&args, Some(root));
        assert_eq!(matched.names, ["z", "a"]);
        assert_eq!(matched.max_workers, Some(2));
        assert_eq!(matched.worker_env, ["TEST_WORKERS_OVERRIDE", "MAX_WORKERS"]);
        assert!(matched.isolated_ports && matched.hook);
        assert_eq!(reg.matches(&args, None).names, ["a"]);
        assert!(reg.matches(&[], Some(root)).names.is_empty());
        assert!(
            !reg.matches(&["worker2", "test"].map(String::from), Some(root))
                .hook
        );
        assert!(reg
            .matches(&["worker", "testing"].map(String::from), Some(root))
            .names
            .is_empty());
    }

    #[test]
    fn markers_must_be_real_files_in_the_worktree() {
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let root = dir.path();
        fs::write(other.path().join("marker"), "").unwrap();
        symlink(other.path(), root.join("sub")).unwrap();
        symlink(other.path().join("marker"), root.join("link")).unwrap();
        for path in ["sub", "sub/marker", "link", "missing"] {
            assert!(!marker_present(root, path));
        }
    }

    #[test]
    fn malformed_plugins_fail_as_a_unit() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let file = root.join("demo.json");
        let invalid = |data: &str| {
            fs::write(&file, data).unwrap();
            assert!(load(root).is_err(), "unexpectedly accepted {data}");
        };
        for rule in [
            json!({"command":"test","max_workers":0}),
            json!({"args_prefix":[],"max_workers":1}),
            json!({"command":"devq","hook":true}),
            json!({"command":"dev-limit","hook":true}),
            json!({"command":"/bin/sh","hook":true}),
            json!({"command":"job","isolated_ports":true}),
            json!({"marker":"file","hook":true}),
            json!({"command":"job","marker":null,"hook":true}),
            json!({"command":"job","hook":true,"unknown":1}),
            json!({"marker":"../file","max_workers":2}),
            json!({"marker":"/file","max_workers":2}),
            json!({"marker":"a/../b","max_workers":2}),
        ] {
            invalid(&plugin("test", rule).to_string());
        }
        for key in [
            "PATH",
            "NODE_OPTIONS",
            "DEV_LIMIT_WORKERS",
            "DEVQ_WORKERS",
            "bad_WORKERS",
        ] {
            invalid(&plugin("test", json!({"command":"job","worker_env":[key]})).to_string());
        }
        let valid = plugin("test", json!({"command":"job","hook":true}));
        for field in ["version", "unknown"] {
            let mut bad = valid.clone();
            bad[field] = json!(2);
            invalid(&bad.to_string());
        }
        invalid(&format!("{valid}{}", " ".repeat(65537)));
        fs::write(root.join("duplicate.json"), valid.to_string()).unwrap();
        invalid(&valid.to_string());
        fs::remove_file(&file).unwrap();
        symlink(root.join("duplicate.json"), &file).unwrap();
        assert!(load(root).is_err());
    }
}
