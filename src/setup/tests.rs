use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    symlink(env::current_exe().unwrap(), dir.path().join("devq")).unwrap();
    dir
}

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

fn inspect(home: &Path, words: &str) -> Report {
    check(
        &args(words),
        home,
        &plugins::Catalog::new(&[]).unwrap(),
        Policy::parse(json!({})),
        &|key| (key == "PATH").then(|| home.into()),
    )
    .unwrap()
}

fn render(r: &Report, words: &str) -> String {
    let mut output = Vec::new();
    let code = r.write(&args(words), &mut output, false).unwrap();
    assert_eq!(code, i32::from(!r.ok));
    String::from_utf8(output).unwrap()
}

#[test]
fn preview_and_doctor_do_not_create_settings() {
    let root = fixture();
    let home = root.path();
    let r = inspect(home, "init");
    assert!(!r.ok && render(&r, "init").contains("--codex"));
    let r = inspect(home, "doctor --claude");
    assert!(!r.ok && render(&r, "doctor").contains("init --dry-run"));
    let r = inspect(home, "init --codex --claude --dry-run");
    assert!(r.ok);
    let data: Value = serde_json::from_str(&render(&r, "init --json")).unwrap();
    assert_eq!(data["clients"][0]["status"], "would-add");
    assert_eq!(data["clients"][1]["matcher"], "^[Bb]ash$");
    assert!(!home.join(".claude").exists() && !home.join(".codex").exists());
    let r = inspect(home, "init --claude --codex");
    assert!(r.ok && r.clients.iter().all(|c| c.status == "added"));
    let r = inspect(home, "doctor");
    assert!(r.ok && render(&r, "doctor").contains("native hook passed"));
    let path = home.join(".codex/hooks.json");
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    let file: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(file["hooks"]["PreToolUse"][0]["matcher"], "^Bash$");
    assert!(inspect(home, "init")
        .clients
        .iter()
        .all(|c| c.status == "configured"));
}

#[test]
fn insertion_preserves_unrelated_bytes_and_symlink() {
    let root = fixture();
    let home = root.path();
    let path = home.join(".claude/settings.json");
    fs::create_dir(path.parent().unwrap()).unwrap();
    let target = home.join("managed.json");
    symlink(&target, &path).unwrap();
    assert!(!inspect(home, "init").ok);
    for original in [
        "  { \"large\":12345678901234567890123456789 }\n",
        r#"{"hooks":{}}"#,
        r#"{"hooks":{ "Stop" : [ ] }}"#,
        r#"{"hooks":{"PreToolUse":[]}}"#,
        r#"{"hooks":{"PreToolUse":[{"matcher":"Read", "hooks":[{"type":"prompt"}, {"type":"command","command":"echo hello"}]}]}}"#,
    ] {
        fs::write(&target, original).unwrap();
        let r = inspect(home, "init");
        assert!(r.ok && path.is_symlink());
        let changed = fs::read_to_string(&target).unwrap();
        let split = original
            .bytes()
            .zip(changed.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        assert!(changed.ends_with(&original[split..]));
        assert!(inspect(home, "doctor").ok);
    }
}

#[test]
fn adding_a_hook_keeps_existing_settings_permissions() {
    let root = fixture();
    let file = root.path().join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, "{}").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(inspect(root.path(), "init").ok);
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn shared_settings_are_checked_before_either_client_writes() {
    let root = fixture();
    let home = root.path();
    let shared = home.join("shared.json");
    fs::write(&shared, "{}").unwrap();
    for name in [".codex/hooks.json", ".claude/settings.json"] {
        let link = home.join(name);
        fs::create_dir(link.parent().unwrap()).unwrap();
        symlink(&shared, link).unwrap();
    }
    for cmd in ["init --dry-run", "init"] {
        let r = inspect(home, cmd);
        assert!(!r.ok && render(&r, cmd).contains("same file"));
        assert_eq!(fs::read_to_string(&shared).unwrap(), "{}");
    }
    assert!(inspect(home, "init --claude").ok);
    assert!(inspect(home, "init").ok);
    assert!(inspect(home, "doctor").ok);
}

#[test]
fn unrelated_hook_programs_are_preserved() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    let other = json!({"matcher":"Read","hooks":[
        {"type":"command","command":"/opt/devq-tools/audit --hook"},
        {"type":"command","command":"custom-devq --hook"}
    ]});
    fs::write(&file, json!({"hooks":{"PreToolUse":[other]}}).to_string()).unwrap();
    assert!(inspect(home, "init").ok);
    assert!(inspect(home, "doctor").ok);
    let changed: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(changed["hooks"]["PreToolUse"][0], other);
    assert_eq!(changed["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
}

#[test]
fn only_inline_codex_hook_commands_block_setup() {
    let root = fixture();
    let home = root.path();
    let dir = home.join(".codex");
    fs::create_dir(&dir).unwrap();
    let config = dir.join("config.toml");
    let text = r#"model = "example" # devq --hook
instructions = "Run devq --hook"
[[hooks.PreToolUse]]
hooks = [{type='command', command='/opt/devq-tools/audit --hook'}]
[hooks.state]
note = "devq --hook"
"#;
    fs::write(&config, text).unwrap();
    assert!(inspect(home, "init").ok);
    assert!(inspect(home, "doctor").ok);
    assert_eq!(fs::read_to_string(&config).unwrap(), text);
    fs::write(
        &config,
        "[[hooks.PreToolUse]]\n[[hooks.PreToolUse.hooks]]\ncommand = '''devq\n--hook'''",
    )
    .unwrap();
    assert!(!inspect(home, "doctor").ok);
}

#[test]
fn discovery_errors_keep_other_clients_in_json_and_prevent_writes() {
    let root = fixture();
    let home = root.path();
    symlink(".codex", home.join(".codex")).unwrap();
    fs::create_dir(home.join(".claude")).unwrap();
    for cmd in ["doctor --json", "init --json"] {
        let report = inspect(home, cmd);
        let data: Value = serde_json::from_str(&render(&report, cmd)).unwrap();
        assert_eq!(data["ok"], false);
        assert_eq!(data["clients"][0]["status"], "error");
        assert!(data["clients"][0]["error"].is_string());
        assert_eq!(data["clients"][1]["client"], "Claude Code");
        assert!(data["clients"][1]["error"].is_null());
        assert!(!home.join(".claude/settings.json").exists());
    }
}

#[test]
fn claude_exec_form_is_recognized_without_registering_a_second_hook() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    let mut hook = json!({"type":"command", "command":"devq", "args":["--hook"]});
    for ok in [true, false] {
        hook["asyncRewake"] = json!(!ok);
        let original =
            json!({"hooks":{"PreToolUse":[{"matcher":"^[Bb]ash$", "hooks":[hook]}]}}).to_string();
        fs::write(&file, &original).unwrap();
        assert_eq!(inspect(home, "init").ok, ok);
        assert_eq!(inspect(home, "doctor").ok, ok);
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
    }
}

#[test]
fn claude_exec_wrappers_require_review_before_another_hook_is_added() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    for (cmd, args) in [
        ("/bin/sh", json!(["-c", "devq --hook"])),
        ("env", json!(["/tools/dev-limit", "--hook"])),
    ] {
        let hook = json!({"type":"command","command":cmd,"args":args});
        let original =
            json!({"hooks":{"PreToolUse":[{"matcher":"^[Bb]ash$","hooks":[hook]}]}}).to_string();
        fs::write(&file, &original).unwrap();
        for command in ["init --dry-run", "init", "doctor"] {
            let r = inspect(home, command);
            assert!(!r.ok && render(&r, command).contains("wrapped"));
            assert_eq!(fs::read_to_string(&file).unwrap(), original);
        }
    }
}

#[test]
fn malformed_or_conflicting_hook_blocks_all_writes() {
    let root = fixture();
    let home = root.path();
    let dir = home.join(".claude");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    for input in [
        "{",
        "null",
        r#"{"hooks":null}"#,
        r#"{"disableAllHooks":true}"#,
        r#"{"hooks":{"PreToolUse":{}}}"#,
        r#"{"hooks":{"PreToolUse":[{}]}}"#,
        r#"{"hooks":{"PreToolUse":[{"hooks":[null]}]}}"#,
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":false}]}]}}"#,
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"  "}]}]}}"#,
    ] {
        fs::write(&path, input).unwrap();
        let r = inspect(home, "init --codex --claude");
        assert!(!r.ok && !home.join(".codex").exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), input);
        assert!(render(&r, "init").contains("error"));
    }
    let group = json!({"matcher":"^[Bb]ash$","hooks":[{"type":"command","command":"devq --hook"}]});
    let groups = std::slice::from_ref(&group);
    let search = Some(home.as_os_str());
    assert!(registered(groups, &CLAUDE, search).unwrap().is_some());
    assert!(registered(groups, &CLAUDE, None).is_err());
    assert!(registered(&[group.clone(), group.clone()], &CLAUDE, search).is_err());
    for (field, value) in [
        ("async", json!(true)),
        ("asyncRewake", json!(true)),
        ("args", json!([])),
        ("enabled", json!(false)),
        ("if", json!("test")),
        ("command", json!("'devq --hook")),
        ("command", json!("/missing/devq --hook")),
        ("command", json!("env devq --hook")),
        ("command", json!("sh -c 'devq --hook'")),
        ("command", json!("true;devq --hook")),
        ("command", json!("(devq --hook)")),
        ("command", json!("(dev-limit --hook )")),
        ("command", json!("devq --hook; echo secret")),
        ("command", json!("devq --hook-other")),
        ("command", json!("devq\n--hook")),
    ] {
        let mut changed = group.clone();
        changed["hooks"][0][field] = value;
        assert!(registered(&[changed], &CLAUDE, search).is_err());
    }
    let mut wrong = group;
    wrong["matcher"] = json!("^Read$");
    assert!(registered(&[wrong], &CLAUDE, search).is_err());
}

#[test]
fn config_errors_and_duplicate_sources_are_reported_before_install() {
    let root = fixture();
    let home = root.path();
    let dir = home.join(".codex");
    fs::create_dir(&dir).unwrap();
    let config = dir.join("config.toml");
    fs::write(&config, "invalid = private_value").unwrap();
    let report = inspect(home, "init");
    assert!(!report.ok && !render(&report, "init").contains("private_value"));
    fs::write(
        &config,
        "[[hooks.PreToolUse.hooks]]\ncommand = 'devq --hook'",
    )
    .unwrap();
    assert!(!inspect(home, "init").ok);
    fs::write(
        &config,
        "[[hooks.PreToolUse]]\nhooks = [{type='command', command='dev-limit --hook'}]",
    )
    .unwrap();
    assert!(!inspect(home, "init").ok);
    assert!(!dir.join("hooks.json").exists());
    fs::write(&config, "# command = 'devq --hook'\n[hooks.state]\n").unwrap();
    assert!(inspect(home, "init --dry-run").ok);
    let plugins = home.join(".config/devq/plugins.d");
    fs::create_dir_all(&plugins).unwrap();
    fs::write(plugins.join("bad.json"), "{").unwrap();
    let report = check(
        &args("init"),
        home,
        &plugins::Catalog::new(&[]).unwrap(),
        Policy::parse(json!({"workers":0})),
        &|_| Some(home.into()),
    )
    .unwrap();
    assert_eq!(report.errors.len(), 2);
    assert!(render(&report, "init").contains("bad.json"));
    assert!(!dir.join("hooks.json").exists());
    for word in ["doctor --dry-run", "init --json --json", "init --bad"] {
        assert!(check(
            &args(word),
            home,
            &plugins::Catalog::new(&[]).unwrap(),
            Policy::parse(json!({})),
            &|_| None
        )
        .is_err());
    }
}

#[test]
fn legacy_alias_is_accepted_only_for_the_current_executable() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".codex/hooks.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    let config = json!({"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[
        {"command":"dev-limit --hook", "type":"command"}
    ]}]}})
    .to_string();
    fs::write(&file, &config).unwrap();
    let alias = home.join("dev-limit");
    assert!(!inspect(home, "doctor").ok);
    symlink(home.join("devq"), &alias).unwrap();
    let report = inspect(home, "init");
    assert!(report.ok && report.clients[0].status == "configured");
    fs::remove_file(&alias).unwrap();
    symlink("/usr/bin/false", &alias).unwrap();
    for command in ["init", "doctor"] {
        let report = inspect(home, command);
        assert!(!report.ok && render(&report, command).contains("different executables"));
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), config);
}

#[test]
fn path_is_quoted_and_configuration_is_never_executed() {
    let root = fixture();
    let dir = root.path().join("a 'quoted' $HOME");
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("devq");
    symlink(env::current_exe().unwrap(), &exe).unwrap();
    let command = hook_command(&exe).unwrap();
    assert_eq!(
        commands::literal_words(&command).unwrap(),
        [exe.to_str().unwrap(), "--hook"]
    );
    assert!(hook_command(Path::new("/tmp/\n/devq")).is_err());
    let config = dir.join("custom");
    let r = check(
        &args("init --claude"),
        root.path(),
        &plugins::Catalog::new(&[]).unwrap(),
        Policy::parse(json!({})),
        &|key| {
            Some(
                if key == "PATH" {
                    dir.clone()
                } else {
                    config.clone()
                }
                .into(),
            )
        },
    )
    .unwrap();
    assert!(r.ok && config.join("settings.json").exists());
    let r = check(
        &args("doctor --claude"),
        root.path(),
        &plugins::Catalog::new(&[]).unwrap(),
        Policy::parse(json!({})),
        &|key| (key == "CLAUDE_CONFIG_DIR").then(|| config.clone().into()),
    )
    .unwrap();
    assert!(r.ok);
    let r = check(
        &args("init --codex"),
        root.path(),
        &plugins::Catalog::new(&[]).unwrap(),
        Policy::parse(json!({})),
        &|_| Some("relative".into()),
    )
    .unwrap();
    assert!(!r.ok && render(&r, "init").contains("must be absolute"));
}

#[test]
fn retargeting_a_settings_link_invalidates_the_pending_edit() {
    let home = fixture();
    let link = home.path().join(".claude/settings.json");
    fs::create_dir(link.parent().unwrap()).unwrap();
    let old = home.path().join("old.json");
    let new = home.path().join("new.json");
    fs::write(&old, "{}").unwrap();
    fs::write(&new, "{}").unwrap();
    symlink(&old, &link).unwrap();
    let mut plan = inspect(home.path(), "init --dry-run");
    assert!(plan.ok);
    fs::remove_file(&link).unwrap();
    symlink(&new, &link).unwrap();
    plan.apply();
    assert!(!plan.ok);
    assert_eq!(fs::read_link(link).unwrap(), new);
    for file in [old, new] {
        assert_eq!(fs::read_to_string(file).unwrap(), "{}");
    }
}

#[test]
fn busy_settings_are_unchanged_until_the_writer_releases_the_lock() {
    let root = fixture();
    let file = root.path().join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, "{}").unwrap();
    let writer = fs::File::open(&file).unwrap();
    writer.try_lock().unwrap();
    let blocked = inspect(root.path(), "init");
    assert!(!blocked.ok && render(&blocked, "init").contains("cannot lock"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
    drop(writer);
    assert!(inspect(root.path(), "init").ok);
    assert!(inspect(root.path(), "doctor").ok);
}

#[test]
fn concurrent_settings_edit_wins() {
    let root = fixture();
    let file = root.path().join("hooks.json");
    fs::write(&file, "edited").unwrap();
    for before in [None, Some("{}".to_owned())] {
        let patch = Change {
            selected: file.clone(),
            before,
            after: "new".into(),
        };
        assert!(patch.save(&file).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
    }
}

#[test]
fn stale_plan_cannot_replace_another_clients_changes() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".codex/hooks.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, "{\n  \"description\": \"leave me here\"\n}\n").unwrap();
    let mut plan = inspect(home, "init --codex --claude --dry-run");
    assert!(plan.ok);
    let rendered = &plan.clients[0].change.as_ref().unwrap().after;
    assert!(rendered.contains("\"leave me here\",\n  \"hooks\""));
    fs::write(&file, "edited").unwrap();
    plan.apply();
    assert!(!plan.ok);
    assert!(render(&plan, "init").contains("settings changed"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
    assert!(!home.join(".claude").exists());
}

#[test]
fn settings_io_and_entry_errors_are_actionable() {
    let root = fixture();
    let home = root.path();
    let file = home.join(".claude/settings.json");
    fs::create_dir_all(&file).unwrap();
    let broken = inspect(home, "doctor --claude");
    assert!(!broken.ok && render(&broken, "doctor").contains("error"));
    let mut preview = inspect(home, "init --codex --dry-run");
    for path in [Path::new("relative/devq"), Path::new("/bin/sh")] {
        assert!(preview.clients[0]
            .inspect(&CODEX, true, Some(path.as_os_str()))
            .is_err());
    }
    let reported = inspect(home, "doctor --codex");
    let output = render(&reported, "doctor");
    for line in ["Codex", "Preview missing"] {
        let mut buf = vec![0; output.find(line).unwrap()];
        assert!(reported
            .write(&args("doctor"), &mut buf.as_mut_slice(), false)
            .is_err());
    }
    assert!(inspect(home, "init --codex").ok);
    let reported = inspect(home, "doctor --codex");
    let output = render(&reported, "doctor");
    let mut buf = vec![0; output.find("Policy, plugins").unwrap()];
    assert!(reported
        .write(&args("doctor"), &mut buf.as_mut_slice(), false)
        .is_err());
    let unexpected = json!({"hookSpecificOutput":{"permissionDecision":"allow"}});
    assert!(validate_decision(&unexpected, "devq -- cargo test", false).is_err());
}

#[cfg(not(feature = "fixtures"))]
#[test]
fn doctor_dispatch_rejects_a_broken_plugin_even_without_client_settings() {
    let root = fixture();
    let plugins = root.path().join(".config/devq/plugins.d");
    fs::create_dir_all(&plugins).unwrap();
    fs::write(plugins.join("invalid.json"), "null").unwrap();
    let rc = crate::cli(
        ["devq", "doctor", "--claude", "--json"]
            .into_iter()
            .map(Into::into),
        || root.path().into(),
        io::empty(),
        crate::emit,
    )
    .unwrap();
    assert_eq!(rc, 1);
}
