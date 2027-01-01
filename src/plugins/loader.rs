//! Installed plugins and a proposed directory share one complete-set validator.
//! Only the installed path can hand a registry to the scheduler.
use super::{read_document_at, valid_name, Catalog, Document, Object, Plugin, Registry, VERSION};
use anyhow::{ensure, Context, Result};
use rustix::fs::{open, Dir, Mode, OFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[cfg(test)]
use std::fs;

fn open_directory(dir: &Path, flags: OFlags) -> io::Result<Dir> {
    let flags = flags | OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    Ok(Dir::new(open(dir, flags, Mode::empty())?)?)
}

fn read_plugin(bytes: &[u8], catalog: &Catalog) -> Result<Plugin> {
    ensure!(
        bytes.len() as u64 <= super::MAX_BYTES,
        "plugin exceeds 64 KiB"
    );
    let Object(plugin): Object<Document> = serde_json::from_slice(bytes)?;
    ensure!(
        plugin.version == VERSION,
        "unsupported plugin version {}, expected {VERSION}",
        plugin.version
    );
    ensure!(valid_name(&plugin.name), "invalid plugin name");
    ensure!(!plugin.rules.is_empty(), "empty rules");
    catalog.compile(plugin)
}

pub(crate) fn compiled<'a>(
    docs: impl Iterator<Item = &'a [u8]>,
    catalog: &Catalog,
) -> Result<Registry> {
    let mut names = HashSet::new();
    let mut plugins = Vec::new();
    for bytes in docs {
        let plugin = read_plugin(bytes, catalog)?;
        ensure!(
            names.insert(plugin.name.clone()),
            "duplicate plugin name {:?}",
            plugin.name
        );
        plugins.push(plugin);
    }
    Ok(Registry(plugins))
}

/// Missing user configuration is normal on a fresh installation.
pub fn load(dir: &Path, catalog: &Catalog) -> Result<Registry> {
    // Existing installations may use a symlink for the plugin directory.
    let mut entries = match open_directory(dir, OFlags::empty()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Registry::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    read_registry(catalog, dir, &mut entries, |_, _| {})
}

// Only explicit checks rescan. Compare file identity and contents, since the
// displayed name, enabled flag and rule count can all survive a rule edit.
struct Candidate {
    // Keep this descriptor alive until the second scan to prevent inode reuse.
    directory: Dir,
    files: Vec<(PathBuf, [u8; 32])>,
    list: Value,
}

pub fn check(dir: &Path, catalog: &Catalog) -> Result<Value> {
    candidate(dir, catalog)?.confirm(dir)
}

impl Candidate {
    fn confirm(self, dir: &Path) -> Result<Value> {
        const CHANGED: &str = "plugin set changed during validation, retry the check";
        let mut entries = candidate_entries(dir)?;
        let first = self.directory.stat()?;
        let second = entries.stat()?;
        ensure!(
            first.st_dev == second.st_dev && first.st_ino == second.st_ino,
            CHANGED
        );
        let mut files = self.files.into_iter();
        read_documents(dir, &mut entries, |path, bytes| {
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

fn candidate_entries(dir: &Path) -> Result<Dir> {
    // Check the final component at open time, including for "draft/" and "draft/.".
    let path: PathBuf = dir.components().collect();
    open_directory(&path, OFlags::NOFOLLOW).with_context(|| format!("read {}", dir.display()))
}

fn candidate(dir: &Path, catalog: &Catalog) -> Result<Candidate> {
    let mut files = Vec::new();
    let mut directory = candidate_entries(dir)?;
    let registry = read_registry(catalog, dir, &mut directory, |path, bytes| {
        files.push((path.to_owned(), Sha256::digest(bytes).into()));
    })?;
    Ok(Candidate {
        directory,
        files,
        list: registry.describe(),
    })
}

fn read_documents(
    dir: &Path,
    entries: &mut Dir,
    mut visit: impl FnMut(&Path, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut names = Vec::new();
    for entry in entries.by_ref() {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if Path::new(name).extension().is_some_and(|ext| ext == "json") {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    // Resolve every entry against the enumerated directory. The joined path is
    // only for reporting, even if the directory is renamed during a scan.
    let fd = entries.fd()?;
    for name in names {
        let path = dir.join(&name);
        let bytes = read_document_at(fd, Path::new(&name))
            .with_context(|| format!("load {}", path.display()))?;
        visit(&path, &bytes)?;
    }
    Ok(())
}

fn read_registry(
    catalog: &Catalog,
    dir: &Path,
    entries: &mut Dir,
    mut record: impl FnMut(&Path, &[u8]),
) -> Result<Registry> {
    let mut names = HashSet::new();
    let mut plugins = Vec::new();
    read_documents(dir, entries, |path, bytes| {
        let plugin =
            read_plugin(bytes, catalog).with_context(|| format!("load {}", path.display()))?;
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
fn compiled_plugins_require_the_current_version() {
    let mut plugin = serde_json::json!({
        "version": 4, "name": "demo", "rules": [{"when":{"command":"check"},"require":{"hook":true}}]
    });
    let validate = |doc: &Value| {
        compiled(
            std::iter::once(doc.to_string().as_bytes()),
            &Catalog::new(&[]).unwrap(),
        )
        .map(drop)
    };
    assert!(validate(&plugin).is_ok());
    for version in [1, 2, 3, 5] {
        plugin["version"] = version.into();
        let error = validate(&plugin).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("unsupported plugin version {version}, expected 4")
        );
    }
}

#[test]
fn recheck_detects_edits_that_keep_the_same_plugin_summary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("a.json");
    let rule = r#"{"version":4,"name":"a","rules":[{"when":{"command":"build"},"require":{"max_workers":1}}]}"#;
    fs::write(&file, rule)?;
    let catalog = Catalog::new(&[])?;
    let original = candidate(root.path(), &catalog)?;
    fs::write(&file, rule.replace(":1}", ":2}"))?;
    let edited = candidate(root.path(), &catalog)?;
    assert_eq!(original.list, edited.list);
    assert!(original.confirm(root.path()).is_err());
    fs::rename(&file, root.path().join("b.json"))?;
    assert!(edited.confirm(root.path()).is_err());
    let before_corruption = candidate(root.path(), &catalog)?;
    fs::write(root.path().join("b.json"), "{")?;
    let error = before_corruption.confirm(root.path()).unwrap_err();
    assert!(
        error.to_string().contains("plugin set changed"),
        "{error:#}"
    );
    let renamed = root.path().join("b.json");
    fs::write(&renamed, rule)?;
    let before_whitespace = candidate(root.path(), &catalog)?;
    fs::write(&renamed, format!("{rule}\n"))?;
    assert!(before_whitespace.confirm(root.path()).is_err());
    let before_add = candidate(root.path(), &catalog)?;
    let extra = root.path().join("c.json");
    fs::write(&extra, rule.replace("\"a\"", "\"c\""))?;
    assert!(before_add.confirm(root.path()).is_err());
    let before_remove = candidate(root.path(), &catalog)?;
    fs::remove_file(extra)?;
    assert!(before_remove.confirm(root.path()).is_err());
    Ok(())
}

#[test]
fn scan_keeps_reading_the_open_directory() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("draft");
    let moved = temp.path().join("moved");
    let other = temp.path().join("other");
    fs::create_dir(&path)?;
    fs::create_dir(&other)?;
    fs::write(path.join("a.json"), "first")?;
    fs::write(path.join("b.json"), "second")?;
    fs::write(other.join("b.json"), "different")?;

    let mut rows = Vec::new();
    read_documents(&path, &mut candidate_entries(&path)?, |_, bytes| {
        rows.push(bytes.to_vec());
        if rows.len() == 1 {
            fs::rename(&path, &moved)?;
            symlink(&other, &path)?;
        }
        Ok(())
    })?;
    assert_eq!(rows, [b"first".to_vec(), b"second".to_vec()]);
    assert!(candidate_entries(&path).is_err());
    Ok(())
}

#[test]
fn recheck_rejects_a_different_directory_with_identical_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("draft");
    fs::create_dir(&path)?;
    let original = candidate(&path, &Catalog::new(&[])?)?;
    fs::rename(&path, temp.path().join("original"))?;
    fs::create_dir(&path)?;
    assert!(original.confirm(&path).is_err());
    Ok(())
}

#[test]
fn installed_directory_alias_and_unicode_names_still_load() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let real = temp.path().join("real");
    let alias = temp.path().join("installed");
    fs::create_dir(&real)?;
    symlink(&real, &alias)?;
    fs::write(
        real.join("测试 插件.json"),
        r#"{"version":4,"name":"test","rules":[{"when":{"command":"build"},"require":{"max_workers":1}}]}"#,
    )?;
    let catalog = Catalog::new(&[])?;
    assert_eq!(load(&alias, &catalog)?.describe(), check(&real, &catalog)?);
    assert_eq!(check(&real, &catalog)?[0]["name"], "test");
    assert!(check(&alias.join("."), &catalog).is_err());
    Ok(())
}
