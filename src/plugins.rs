//! User-installed declarative scheduling rules. A repository can supply a
//! marker file, but never supplies executable code or a plugin definition.
use anyhow::{ensure, Result};
use serde::{de, Deserialize, Deserializer};
use serde_json::{json, Value};
use std::rc::Rc;
use std::{
    cell::LazyCell,
    collections::HashSet,
    fs,
    io::Read,
    os::fd::AsFd,
    path::{Path, PathBuf},
};

const VERSION: u32 = 4;
const MAX_BYTES: u64 = 64 * 1024;

#[cfg(any(test, feature = "fixtures"))]
pub(crate) mod proposal;

mod capabilities;
pub(crate) use capabilities::Catalog;
pub use capabilities::{Capability, Effect, Lock, Matcher, Quota, Request};
mod loader;
pub(crate) use loader::compiled;
pub use loader::{check, load};

fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

// Each optional prefix is an uppercase identifier beginning with a letter.
pub(crate) fn valid_worker_key(mut key: &str) -> bool {
    while !matches!(
        key,
        "WORKERS"
            | "WORKERS_OVERRIDE"
            | "WORKER_COUNT"
            | "MAX_THREADS"
            | "MAX_FORKS"
            | "CONCURRENCY"
            | "BUILD_JOBS"
    ) {
        let Some((prefix, rest)) = key.split_once('_') else {
            return false;
        };
        if !prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_uppercase)
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return false;
        }
        key = rest;
    }
    true
}

fn valid_marker(marker: &str) -> bool {
    !marker.contains(['\\', '\0']) && marker.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

#[derive(Default)]
pub struct Registry(Vec<Plugin>);

#[derive(Default, PartialEq, Eq, Clone)]
pub struct Effects {
    pub names: Vec<String>,
    pub max_workers: Option<usize>,
    pub worker_env: Vec<String>,
    pub hook: bool,
    pub isolated_ports: bool,
    pub port_markers: Vec<String>,
    pub(crate) requests: Vec<Request>,
    /// Present only for an explicit rule explanation, never in timing records.
    pub sources: Option<Vec<Value>>,
}

// Serde's derived structs also accept positional arrays. Policy objects
// require named fields, including inside lists. Keep the borrowed JSON slices.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Visitor<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        de.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<'a> {
    version: u32,
    name: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default, borrow)]
    templates: capabilities::Fields<'a>,
    #[serde(borrow)]
    rules: Vec<Object<capabilities::Row<'a>>>,
}

struct Plugin {
    name: String,
    enabled: bool,
    rules: Vec<Rule>,
}

fn enabled() -> bool {
    true
}

struct Rule {
    command: Option<String>,
    args_prefix: Vec<String>,
    marker: Option<String>,
    conditions: Vec<Matcher>,
    require: Rc<Constraints>,
}

#[derive(Default)]
struct Constraints {
    template: Option<String>,
    fields: Vec<&'static str>,
    max_workers: Option<usize>,
    worker_env: Vec<String>,
    hook: bool,
    isolated_ports: bool,
    requests: Vec<Request>,
}

impl Rule {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.command.is_some()
                || self.marker.is_some()
                || !self.args_prefix.is_empty()
                || !self.conditions.is_empty(),
            "a rule condition is required"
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
        if self.require.hook {
            ensure!(
                self.command
                    .as_deref()
                    .is_some_and(|cmd| !matches!(cmd, "devq" | "dev-limit")),
                "hook requires a command other than devq or dev-limit"
            );
        }
        ensure!(
            !self.require.isolated_ports || self.marker.is_some(),
            "isolated_ports requires a marker"
        );
        Ok(())
    }

    fn matches<'a>(
        &self,
        program: &str,
        rest: &[String],
        root: impl FnOnce() -> Option<&'a Path>,
    ) -> bool {
        self.command.as_deref().is_none_or(|s| s == program)
            && rest.starts_with(&self.args_prefix)
            && self.conditions.iter().all(|matches| matches(program, rest))
            && self
                .marker
                .as_ref()
                .is_none_or(|marker| root().is_some_and(|dir| marker_present(dir, marker)))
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

#[cfg(feature = "fixtures")]
pub(crate) fn read_document(path: &Path) -> Result<Vec<u8>> {
    read_document_at(rustix::fs::CWD, path)
}

fn read_document_at(dir: impl AsFd, path: &Path) -> Result<Vec<u8>> {
    use rustix::fs::{openat, Mode, OFlags};
    // Refuse symbolic links and avoid blocking on named pipes.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::File::from(openat(dir, path, flags, Mode::empty())?);
    ensure!(file.metadata()?.is_file(), "expected a regular file");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "plugin exceeds 64 KiB");
    Ok(bytes)
}

fn command_parts(args: &[String]) -> Option<(&str, &[String])> {
    let (program, rest) = args.split_first()?;
    Some((Path::new(program).file_name()?.to_str()?, rest))
}

impl Registry {
    // A hook only needs the first match. Avoid collecting scheduling effects
    // or resolving the checkout until an applicable rule requires a marker.
    pub fn requires_hook(&self, args: &[String], root: impl FnOnce() -> Option<PathBuf>) -> bool {
        let Some((command, rest)) = command_parts(args) else {
            return false;
        };
        let root = LazyCell::new(root);
        self.0
            .iter()
            .filter(|p| p.enabled)
            .flat_map(|p| &p.rules)
            .any(|rule| rule.require.hook && rule.matches(command, rest, || root.as_deref()))
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.0.iter().any(|plugin| plugin.enabled)
    }

    pub fn describe(&self) -> Value {
        self.0
            .iter()
            .map(|p| json!({"version": VERSION, "name": p.name, "enabled": p.enabled, "rules": p.rules.len()}))
            .collect()
    }

    #[cfg(test)]
    fn matches(&self, args: &[String], root: Option<&Path>) -> Effects {
        self.evaluate(args, || root.map(Path::to_owned), false)
    }

    pub fn evaluate(
        &self,
        args: &[String],
        root: impl FnOnce() -> Option<PathBuf>,
        trace: bool,
    ) -> Effects {
        let root = LazyCell::new(root);
        let mut effects = Effects {
            sources: trace.then(Vec::new),
            ..Default::default()
        };
        let Some((command, rest)) = command_parts(args) else {
            return effects;
        };
        let mut seen = HashSet::new();
        for plugin in self.0.iter().filter(|p| p.enabled) {
            let mut matched = false;
            for (index, rule) in plugin.rules.iter().enumerate() {
                if !rule.matches(command, rest, || root.as_deref()) {
                    continue;
                }
                matched = true;
                let required = &rule.require;
                if let Some(sources) = &mut effects.sources {
                    let mut source =
                        json!({"plugin":plugin.name,"rule":index+1,"effects":required.fields});
                    if let Some(name) = &required.template {
                        source["template"] = json!(name);
                    }
                    sources.push(source);
                }
                effects.requests.extend_from_slice(&required.requests);
                if let Some(cap) = required.max_workers {
                    effects.max_workers = Some(cap.min(effects.max_workers.unwrap_or(cap)));
                }
                for key in &required.worker_env {
                    if seen.insert(key) {
                        effects.worker_env.push(key.clone());
                    }
                }
                effects.hook |= required.hook;
                if required.isolated_ports {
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

    fn load(dir: &Path) -> Result<Registry> {
        super::load(dir, &Catalog::new(&[])?)
    }

    fn row(mut fields: Value) -> Value {
        let mut when = json!({});
        for key in ["command", "args_prefix", "marker"] {
            if let Some(v) = fields.as_object_mut().unwrap().remove(key) {
                when[key] = v;
            }
        }
        json!({"when":when, "require":fields})
    }

    fn plugin(name: &str, rule: Value) -> Value {
        json!({"version":4,"name":name,"rules":[row(rule)]})
    }

    #[test]
    fn hook_resolves_only_relevant_markers_once() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("present"), "").unwrap();
        let mut off = plugin(
            "off",
            json!({"command":"other","marker":"present","hook":true}),
        );
        off["enabled"] = json!(false);
        fs::write(dir.path().join("off.json"), off.to_string()).unwrap();
        let mut enabled = json!({"version":4,"name":"on","rules":[
            {"marker":"present","max_workers":1},
            {"command":"jest","args_prefix":["run"],"marker":"absent","hook":true},
            {"command":"jest","args_prefix":["run"],"marker":"present","hook":true},
            {"command":"build","hook":true}
        ]});
        for r in enabled["rules"].as_array_mut().unwrap() {
            *r = row(r.take());
        }
        fs::write(dir.path().join("on.json"), enabled.to_string()).unwrap();
        let registry = load(dir.path()).unwrap();
        for (args, expected, lookups) in [
            (["other", "run"], false, 0),
            (["jest", "running"], false, 0),
            (["jest@1", "run"], false, 0),
            (["build", "run"], true, 0),
            (["/bin/jest", "run"], true, 1),
        ] {
            let args = args.map(String::from);
            let mut calls = 0;
            let hook = registry.requires_hook(&args, || {
                calls += 1;
                Some(dir.path().to_owned())
            });
            assert_eq!(hook, registry.matches(&args, Some(dir.path())).hook);
            assert_eq!((hook, calls), (expected, lookups), "{args:?}");
        }
        assert!(!registry.requires_hook(&["jest", "run"].map(String::from), || None));
        let args = ["jest", "run"].map(String::from);
        let mut calls = 0;
        let effects = registry.evaluate(
            &args,
            || {
                calls += 1;
                Some(dir.path().to_owned())
            },
            true,
        );
        assert_eq!(calls, 1);
        assert!(effects.hook && effects.max_workers == Some(1));
        let no_marker = load(tempdir().unwrap().path()).unwrap();
        assert!(
            !no_marker
                .evaluate(&args, || panic!("unexpected lookup"), false)
                .hook
        );
    }

    #[test]
    fn identifiers_follow_the_ascii_grammar() {
        let names = regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$").unwrap();
        for name in [
            "",
            "_a",
            ".",
            "a.0_b-C",
            "é",
            "a\n",
            &"0".repeat(64),
            &"x".repeat(65),
        ] {
            assert_eq!(valid_name(name), names.is_match(name), "{name:?}");
        }
        let keys = regex::Regex::new(
            r"^(?:[A-Z][A-Z0-9]*_)*(?:WORKERS(?:_OVERRIDE)?|WORKER_COUNT|MAX_THREADS|MAX_FORKS|CONCURRENCY|BUILD_JOBS)$"
        ).unwrap();
        for prefix in [
            "",
            "A_",
            "A1_B0_",
            "_",
            "1A_",
            "F__G_",
            "é_",
            "A_b_",
            "DEVQ_",
            "DEV_LIMIT_",
            &format!("{}_", "A".repeat(120)),
        ] {
            for suffix in [
                "WORKERS",
                "WORKERS_OVERRIDE",
                "WORKER_COUNT",
                "MAX_THREADS",
                "MAX_FORKS",
                "CONCURRENCY",
                "BUILD_JOBS",
                "WORKERS\n",
                "WORKER",
                "JOBS",
                "",
            ] {
                let key = format!("{prefix}{suffix}");
                let rule = plugin("env", json!({"command":"job","worker_env":[key]})).to_string();
                let expected = keys.is_match(&key)
                    && key.len() <= 128
                    && !key.starts_with("DEVQ_")
                    && !key.starts_with("DEV_LIMIT_");
                assert_eq!(
                    Catalog::new(&[])
                        .unwrap()
                        .compile(serde_json::from_str(&rule).unwrap())
                        .is_ok(),
                    expected,
                    "{key:?}"
                );
            }
        }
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
        base["rules"].as_array_mut().unwrap().push(row(json!({
            "command":"worker","marker":"package.json.marker","args_prefix":["test"],"max_workers":4
        })));
        fs::write(root.join("10-z.json"), base.to_string()).unwrap();
        fs::write(root.join("30-a.json"), plugin("a", json!({
            "args_prefix":["test"],"max_workers":3,"worker_env":["TEST_WORKERS_OVERRIDE","MAX_WORKERS"]
        })).to_string()).unwrap();
        let reg = load(root).unwrap();
        assert!(!reg.is_empty());
        assert_eq!(
            reg.describe(),
            json!([
                {"version":4,"name":"z","enabled":true,"rules":2},
                {"version":4,"name":"off","enabled":false,"rules":1},
                {"version":4,"name":"a","enabled":true,"rules":1}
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
