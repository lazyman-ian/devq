//! Installed plugins and a proposed directory share one complete-set validator.
//! Only the installed path can hand a registry to the scheduler.
use super::{read_document, valid_name, Plugin, Registry};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

fn read_plugin(bytes: &[u8]) -> Result<Plugin> {
    let plugin: Plugin = serde_json::from_slice(bytes)?;
    ensure!(plugin.version == 1, "unsupported plugin version");
    ensure!(valid_name(&plugin.name), "invalid plugin name");
    ensure!(!plugin.rules.is_empty(), "empty rules");
    for (index, rule) in plugin.rules.iter().enumerate() {
        rule.validate()
            .with_context(|| format!("rule {}", index + 1))?;
    }
    Ok(plugin)
}

/// Missing user configuration is normal on a fresh installation.
pub fn load(dir: &Path) -> Result<Registry> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Registry::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    read_registry(entries, |_, _| {})
}

// Only explicit checks rescan. Compare file identity and contents, since the
// displayed name, enabled flag and rule count can all survive a rule edit.
struct Candidate {
    files: Vec<(PathBuf, [u8; 32])>,
    list: Value,
}

pub fn check(dir: &Path) -> Result<Value> {
    candidate(dir)?.confirm(dir)
}

impl Candidate {
    fn confirm(self, dir: &Path) -> Result<Value> {
        const CHANGED: &str = "plugin set changed during validation, retry the check";
        let mut files = self.files.into_iter();
        read_documents(candidate_entries(dir)?, |path, bytes| {
            let (expected, digest) = files.next().context(CHANGED)?;
            ensure!(
                path == expected && Sha256::digest(bytes)[..] == digest,
                CHANGED
            );
            Ok(())
        })?;
        ensure!(files.next().is_none(), CHANGED);
        Ok(self.list)
    }
}

fn candidate_entries(dir: &Path) -> Result<fs::ReadDir> {
    // Strip trailing separators so a final symlink cannot masquerade as a directory.
    let path: PathBuf = dir.components().collect();
    let meta = fs::symlink_metadata(&path).with_context(|| format!("inspect {}", dir.display()))?;
    ensure!(
        meta.is_dir(),
        "expected a plugin directory: {}",
        dir.display()
    );
    fs::read_dir(&path).with_context(|| format!("read {}", dir.display()))
}

fn candidate(dir: &Path) -> Result<Candidate> {
    let mut files = Vec::new();
    let registry = read_registry(candidate_entries(dir)?, |path, bytes| {
        files.push((path.to_owned(), Sha256::digest(bytes).into()));
    })?;
    Ok(Candidate {
        files,
        list: registry.describe(),
    })
}

fn read_documents(
    entries: fs::ReadDir,
    mut visit: impl FnMut(&Path, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort_unstable();
    for path in paths {
        let bytes = read_document(&path).with_context(|| format!("load {}", path.display()))?;
        visit(&path, &bytes)?;
    }
    Ok(())
}

fn read_registry(entries: fs::ReadDir, mut record: impl FnMut(&Path, &[u8])) -> Result<Registry> {
    let mut names = HashSet::new();
    let mut plugins = Vec::new();
    read_documents(entries, |path, bytes| {
        let plugin = read_plugin(bytes).with_context(|| format!("load {}", path.display()))?;
        record(path, bytes);
        ensure!(
            names.insert(plugin.name.clone()),
            "duplicate plugin name {:?} in {}",
            plugin.name,
            path.display()
        );
        plugins.push(plugin);
        Ok(())
    })?;
    Ok(Registry(plugins))
}

#[test]
fn recheck_detects_edits_that_keep_the_same_plugin_summary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("a.json");
    let rule = r#"{"version":1,"name":"a","rules":[{"command":"build","max_workers":1}]}"#;
    fs::write(&file, rule)?;
    let original = candidate(root.path())?;
    fs::write(&file, rule.replace(":1}", ":2}"))?;
    let edited = candidate(root.path())?;
    assert_eq!(original.list, edited.list);
    assert!(original.confirm(root.path()).is_err());
    fs::rename(&file, root.path().join("b.json"))?;
    assert!(edited.confirm(root.path()).is_err());
    let before_corruption = candidate(root.path())?;
    fs::write(root.path().join("b.json"), "{")?;
    let error = before_corruption.confirm(root.path()).unwrap_err();
    assert!(
        error.to_string().contains("plugin set changed"),
        "{error:#}"
    );
    let renamed = root.path().join("b.json");
    fs::write(&renamed, rule)?;
    let before_whitespace = candidate(root.path())?;
    fs::write(&renamed, format!("{rule}\n"))?;
    assert!(before_whitespace.confirm(root.path()).is_err());
    let before_add = candidate(root.path())?;
    let extra = root.path().join("c.json");
    fs::write(&extra, rule.replace("\"a\"", "\"c\""))?;
    assert!(before_add.confirm(root.path()).is_err());
    let before_remove = candidate(root.path())?;
    fs::remove_file(extra)?;
    assert!(before_remove.confirm(root.path()).is_err());
    Ok(())
}
