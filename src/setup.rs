//! User-level PreToolUse registration. Never run commands found in settings.
use crate::{clients, commands, plugins, Policy};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

struct Client {
    name: &'static str,
    flag: &'static str,
    variable: &'static str,
    directory: &'static str,
    file: &'static str,
    matcher: &'static str,
    note: &'static str,
}

const CODEX: Client = Client {
    name: "Codex",
    flag: "--codex",
    variable: "CODEX_HOME",
    directory: ".codex",
    file: "hooks.json",
    matcher: "^Bash$",
    note: "Review the command in Codex /hooks. Trust is managed by Codex.",
};
const CLAUDE: Client = Client {
    name: "Claude Code",
    flag: "--claude",
    variable: "CLAUDE_CONFIG_DIR",
    directory: ".claude",
    file: "settings.json",
    matcher: "^[Bb]ash$",
    note: "DSH Desktop can share this file via its Claude Code hooks plugin. Restart Desktop after changes.",
};

fn is_devq(path: &Path) -> bool {
    path.ends_with("devq") || path.ends_with("dev-limit")
}

fn executable(program: &str, search: Option<&OsStr>) -> Result<PathBuf> {
    let path = if matches!(program, "devq" | "dev-limit") {
        env::split_paths(search.context("PATH is unset")?)
            .map(|dir| dir.join(program))
            .find(|p| commands::executable_file(p))
            .with_context(|| format!("install {program} on PATH before registering a hook"))?
    } else {
        let path = PathBuf::from(program);
        ensure!(is_devq(&path), "review the existing hook command");
        ensure!(
            commands::executable_file(&path),
            "hook executable is missing or not executable"
        );
        path
    };
    ensure!(path.is_absolute(), "use an absolute directory on PATH");
    ensure!(
        path.canonicalize()? == env::current_exe()?.canonicalize()?,
        "hook and current devq are different executables, verify the intended installation"
    );
    Ok(path)
}

fn mentions_hook(s: &str) -> bool {
    // Other tools also support --hook. Compare the program name, not the
    // enclosing directory. Keep ambiguous shell wrappers for manual review.
    const OPERATORS: &[char] = &[';', '|', '&', '(', ')', '{', '}', '<', '>', '`'];
    if let Some([program, flag]) = commands::literal_words(s).as_deref() {
        if flag == "--hook" && !program.contains(OPERATORS) {
            return is_devq(Path::new(program));
        }
    }
    s.contains("--hook")
        && s.split(|c: char| {
            c.is_ascii_whitespace() || matches!(c, '\'' | '"') || OPERATORS.contains(&c)
        })
        .any(|word| is_devq(Path::new(word)))
}

fn inline_hook(value: &toml::Value) -> bool {
    match value {
        toml::Value::Array(items) => items.iter().any(inline_hook),
        toml::Value::Table(table) => {
            table
                .get("command")
                .and_then(toml::Value::as_str)
                .is_some_and(mentions_hook)
                || table.get("hooks").is_some_and(inline_hook)
        }
        _ => false,
    }
}

fn hook_command(entry: &Path) -> Result<String> {
    Ok(format!("{} --hook", clients::shell_entry(entry)?))
}

// An exec-form wrapper may contain a shell script or a separate program
// and flag. Never run the wrapper to decide whether it calls devq.
fn wrapped_hook(args: &[Value]) -> bool {
    args.iter()
        .any(|arg| arg.as_str().is_some_and(mentions_hook))
        || args.windows(2).any(|pair| {
            pair[1] == "--hook" && pair[0].as_str().is_some_and(|s| is_devq(Path::new(s)))
        })
}

fn registered(
    groups: &[Value],
    client: &Client,
    search: Option<&OsStr>,
) -> Result<Option<(String, String)>> {
    let mut found = None;
    for group in groups {
        for hook in group["hooks"]
            .as_array()
            .context("expected a PreToolUse hooks array")?
        {
            let kind = hook["type"]
                .as_str()
                .context("expected a PreToolUse hook type")?;
            if kind != "command" {
                continue;
            }
            let cmd = hook["command"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("expected a nonempty PreToolUse command")?;
            // Claude's exec form passes args directly. Convert only the
            // display value to shell form, leaving the registration intact.
            let display;
            let cmd = if let Some(args) = hook.get("args") {
                ensure!(!mentions_hook(cmd), "review the mixed command and args");
                let argv = args.as_array().context("expected a hook args array")?;
                ensure!(
                    !wrapped_hook(argv),
                    "review the wrapped devq hook before installing"
                );
                if !is_devq(Path::new(cmd)) || !argv.iter().any(|arg| arg == "--hook") {
                    continue;
                }
                ensure!(
                    client.flag == CLAUDE.flag && *args == json!(["--hook"]),
                    "review the custom devq hook arguments"
                );
                display = hook_command(Path::new(cmd))?;
                display.as_str()
            } else if mentions_hook(cmd) {
                cmd
            } else {
                continue;
            };
            ensure!(
                !cmd.trim().contains(['\r', '\n']),
                "review the multiline devq hook before installing"
            );
            let words =
                commands::literal_words(cmd).context("check the existing devq hook quoting")?;
            let [program, flag] = words.as_slice() else {
                bail!("review the custom devq hook before installing");
            };
            ensure!(found.is_none(), "duplicate devq hooks");
            ensure!(
                flag == "--hook"
                    && hook["async"] != true
                    && hook["asyncRewake"] != true
                    && hook["enabled"] != false
                    && group["enabled"] != false
                    && group.get("if").is_none()
                    && hook.get("if").is_none(),
                "review the custom devq hook before installing"
            );
            executable(program, search)?;
            let matcher = group["matcher"].as_str().unwrap_or_default();
            ensure!(
                matcher == client.matcher || matcher == "^[Bb]ash$",
                "existing devq matcher differs, expected {}",
                client.matcher
            );
            found = Some((cmd.to_owned(), matcher.to_owned()));
        }
    }
    Ok(found)
}

// Borrow just the JSON containers on the path to PreToolUse. Inserting one
// member leaves every existing byte (including numbers and key order) intact.
type Object<'a> = BTreeMap<String, &'a RawValue>;

struct Change {
    selected: PathBuf,
    before: Option<String>,
    after: String,
}

fn open_settings(path: &Path) -> io::Result<fs::File> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(file)
}

fn read_settings(path: &Path) -> io::Result<String> {
    io::read_to_string(open_settings(path)?)
}

impl Change {
    fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(self.after.as_bytes())?;
        if let Some(before) = &self.before {
            // Serialize the final comparison and replacement with other
            // cooperating writers. Re-read by path in case it was replaced.
            let current = open_settings(path)?;
            current
                .try_lock()
                .context("cannot lock settings, retry init")?;
            // Retain the existing Unix mode. Newly created files stay private.
            temp.as_file()
                .set_permissions(current.metadata()?.permissions())?;
            ensure!(
                read_settings(path)? == *before && self.selected.canonicalize()? == path,
                "settings changed, rerun init"
            );
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Registration {
    client: &'static str,
    path: PathBuf,
    matcher: String,
    status: &'static str,
    command: Option<String>,
    error: Option<String>,
    note: &'static str,
    #[serde(skip)]
    change: Option<Change>,
}

impl Registration {
    fn inspect(&mut self, client: &Client, install: bool, search: Option<&OsStr>) -> Result<()> {
        ensure!(
            self.path.is_absolute(),
            "{} must be absolute",
            client.variable
        );
        // Codex combines both files. Leave inline commands and trust records
        // alone, and ask for review instead of adding a second invocation.
        if client.flag == CODEX.flag {
            let toml = self.path.with_file_name("config.toml");
            if toml.try_exists()? {
                let text = read_settings(&toml).context("read config.toml")?;
                let config = toml::from_str::<toml::Table>(&text)
                    .map_err(|_| anyhow::anyhow!("invalid Codex config.toml"))?;
                ensure!(
                    !config
                        .get("hooks")
                        .and_then(|h| h.get("PreToolUse"))
                        .is_some_and(inline_hook),
                    "possible devq hook in config.toml, check for duplicate commands"
                );
            }
        }
        let selected = self.path.clone();
        if self.path.is_symlink() || self.path.try_exists()? {
            self.path = self
                .path
                .canonicalize()
                .context("resolve settings symlink")?;
        }
        let before = match read_settings(&self.path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let text = before.as_deref().unwrap_or("{}");
        let root: Object = serde_json::from_str(text).context("invalid settings object")?;
        ensure!(
            !root
                .get("disableAllHooks")
                .is_some_and(|v| v.get() == "true"),
            "disableAllHooks is enabled"
        );
        let hooks: Option<Object> = root
            .get("hooks")
            .map(|h| serde_json::from_str(h.get()))
            .transpose()
            .context("expected a hooks object")?;
        let pre = hooks.as_ref().and_then(|h| h.get("PreToolUse"));
        let groups: Vec<Value> = match pre {
            Some(raw) => serde_json::from_str(raw.get()).context("expected a PreToolUse array")?,
            None => vec![],
        };
        if let Some((command, matcher)) = registered(&groups, client, search)? {
            self.status = "configured";
            self.command = Some(command);
            self.matcher = matcher;
            return Ok(());
        }
        if !install {
            self.status = "missing";
            return Ok(());
        }
        // Register the public PATH entry, never its versioned symlink target.
        let command = hook_command(&executable("devq", search)?)?;
        let group = json!({
            "matcher":client.matcher,
            "hooks":[{"type":"command","command":command,"timeout":5}]
        });
        let (container, empty, item) = if let Some(array) = pre {
            (array.get(), groups.is_empty(), group.to_string())
        } else if let Some(object) = hooks {
            (
                root["hooks"].get(),
                object.is_empty(),
                format!(r#""PreToolUse":[{group}]"#),
            )
        } else {
            (
                text.trim(),
                root.is_empty(),
                format!(r#""hooks":{{"PreToolUse":[{group}]}}"#),
            )
        };
        let close = text.substr_range(container).unwrap().end - 1;
        let offset = text[..close].trim_end().len();
        let comma = if empty { "" } else { "," };
        let space = &text[offset..close];
        let indent = if space.contains('\n') { "  " } else { "" };
        let after = format!(
            "{}{comma}{space}{indent}{item}{}",
            &text[..offset],
            &text[offset..]
        );
        self.command = Some(command);
        self.change = Some(Change {
            selected,
            before,
            after,
        });
        self.status = "would-add";
        Ok(())
    }
}

fn validate_decision(result: &Value, cmd: &str, deny: bool) -> Result<()> {
    let valid = if deny {
        result["hookSpecificOutput"]["permissionDecision"] == "deny"
    } else {
        result == &json!({})
    };
    ensure!(valid, "unexpected PreToolUse decision for {cmd}");
    Ok(())
}

fn check_handler(home: &Path, catalog: &plugins::Catalog) -> Result<()> {
    let registry = plugins::load(&home.join(".config/devq/plugins.d"), catalog)?;
    for (cmd, deny) in [("cargo test", true), ("devq -- cargo test", false)] {
        let payload = json!({"tool_name":"Bash","tool_input":{"command":cmd}});
        let result = clients::pre_tool_use(&payload, &registry, Path::new("devq"));
        validate_decision(&result, cmd, deny)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Report {
    ok: bool,
    clients: Vec<Registration>,
    errors: Vec<String>,
}

impl Report {
    fn apply(&mut self) {
        for r in &mut self.clients {
            if let Some(change) = r.change.take() {
                if let Err(e) = change.save(&r.path) {
                    r.error = Some(format!("{e:#}"));
                    r.status = "error";
                    self.ok = false;
                    break;
                }
                r.status = "added";
            }
        }
    }

    fn write(&self, args: &[String], out: &mut dyn Write, agent: bool) -> Result<i32> {
        if agent || args.iter().any(|arg| arg == "--json") {
            writeln!(out, "{}", serde_json::to_string(self)?)?;
        } else {
            let style = crate::output::Style::for_stream(&io::stdout());
            let title = if args.iter().any(|a| a == "--dry-run") {
                "devq   init (dry run)"
            } else if args[0] == "init" {
                "devq   init"
            } else {
                "devq   doctor"
            };
            let status = if self.ok {
                style.ok("OK")
            } else {
                style.error("Needs attention")
            };
            writeln!(out, "{}   {status}", style.title(title))?;
            for error in &self.errors {
                writeln!(out, "  {}   {error}", style.error("Error"))?;
            }
            for item in &self.clients {
                let state = match item.status {
                    "configured" | "added" => style.ok(item.status),
                    "error" => style.error(item.status),
                    _ => style.warn(item.status),
                };
                writeln!(
                    out,
                    "\n  {:<12} {state}   {}",
                    item.client,
                    item.path.display()
                )?;
                if let Some(command) = &item.command {
                    writeln!(out, "  PreToolUse   {}   {command}", item.matcher)?;
                }
                if let Some(error) = &item.error {
                    writeln!(out, "  {}   {error}", style.error("Error"))?;
                }
                writeln!(out, "  {}", style.muted(item.note))?;
            }
            if args[0] == "doctor" {
                if self.ok {
                    writeln!(
                        out,
                        "\nPolicy, plugins and native hook passed. Client activation is not tested."
                    )?;
                } else if self.clients.iter().any(|c| c.status == "missing") {
                    writeln!(
                        out,
                        "\nPreview missing hooks with devq init --dry-run and the same client flags."
                    )?;
                }
            }
        }
        Ok(i32::from(!self.ok))
    }
}

fn check(
    args: &[String],
    home: &Path,
    catalog: &plugins::Catalog,
    policy: Result<Policy>,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Report> {
    let init = args[0] == "init";
    let flags = &args[1..];
    let has = |flag: &str| flags.iter().any(|a| a == flag);
    for (i, flag) in flags.iter().enumerate() {
        ensure!(
            !flags[..i].contains(flag)
                && (matches!(flag.as_str(), "--codex" | "--claude" | "--json")
                    || init && flag == "--dry-run"),
            "invalid option for {}: {flag}",
            args[0]
        );
    }
    let explicit = has(CODEX.flag) || has(CLAUDE.flag);
    let search = var("PATH");
    let mut registrations = Vec::new();
    let mut errors = vec![];
    if let Err(e) = policy {
        errors.push(format!("policy: {e:#}"));
    }
    if let Err(e) = check_handler(home, catalog) {
        errors.push(format!("hook: {e:#}"));
    }
    for client in [&CODEX, &CLAUDE] {
        let dir = var(client.variable)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(client.directory));
        if explicit && !has(client.flag) {
            continue;
        }
        let mut r = Registration {
            client: client.name,
            path: dir.join(client.file),
            matcher: client.matcher.to_owned(),
            status: "error",
            command: None,
            error: None,
            note: client.note,
            change: None,
        };
        if !explicit && dir.is_absolute() {
            match dir.try_exists() {
                Ok(false) => continue,
                Ok(true) => {}
                Err(e) => {
                    r.error = Some(format!("check client directory: {e}"));
                    registrations.push(r);
                    continue;
                }
            }
        }
        if let Err(e) = r.inspect(client, init, search.as_deref()) {
            r.error = Some(format!("{e:#}"));
        }
        registrations.push(r);
    }
    if registrations.is_empty() {
        errors.push("No client directories found. Select --codex or --claude.".to_owned());
    }
    if let [codex, claude] = registrations.as_slice() {
        if codex.path == claude.path && codex.change.is_some() && claude.change.is_some() {
            errors.push("Both clients share the same file. Run devq init --claude once to register both Bash and bash.".to_owned());
        }
    }
    let ok = errors.is_empty()
        && registrations
            .iter()
            .all(|r| r.error.is_none() && r.status != "missing");
    let mut report = Report {
        ok,
        clients: registrations,
        errors,
    };
    if ok && init && !has("--dry-run") {
        report.apply();
    }
    Ok(report)
}

pub fn run(args: &[String], home: &Path, catalog: &plugins::Catalog) -> Result<i32> {
    check(args, home, catalog, Policy::load(), &|key| env::var_os(key))?.write(
        args,
        &mut io::stdout().lock(),
        crate::output::agent(),
    )
}

#[cfg(test)]
mod tests;
