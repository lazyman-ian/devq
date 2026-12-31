//! Client protocol adapters. Normalize shell requests before inspecting the
//! command. A client that shares a protocol also shares its response format.
use crate::{commands, plugins::Registry};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

struct ShellRequest<'a> {
    command: &'a str,
    cwd: &'a Path,
}

fn decode_pre_tool_use(payload: &Value) -> Option<ShellRequest<'_>> {
    match payload["tool_name"].as_str()? {
        "Bash" | "bash" | "exec_command" => {}
        _ => return None,
    }
    let input = &payload["tool_input"];
    // Only fall back to cmd when command is absent. A malformed command
    // must never cause a decision about a different field.
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))?
        .as_str()?;
    let cwd = payload["cwd"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .unwrap_or(Path::new("."));
    Some(ShellRequest { command, cwd })
}

// Both the registration and the retry instruction must name one shell word.
pub fn shell_entry(entry: &Path) -> Result<String> {
    let path = entry.to_str().context("devq path is not UTF-8")?;
    ensure!(!path.contains(['\r', '\n']), "invalid newline in devq path");
    if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_-.+".contains(&b))
    {
        Ok(path.to_owned())
    } else {
        Ok(format!("'{}'", path.replace('\'', "'\\''")))
    }
}

pub fn pre_tool_use(payload: &Value, registry: &Registry, entry: &Path) -> Value {
    inspect(payload, registry, entry, &[])
}

pub(crate) fn inspect(
    payload: &Value,
    registry: &Registry,
    entry: &Path,
    extensions: &[&dyn crate::foreground::Plugin],
) -> Value {
    let queued = decode_pre_tool_use(payload).is_some_and(|request| {
        if extensions.is_empty() {
            commands::requires_queue(request.command, request.cwd, registry)
        } else {
            commands::requires_with(request.command, request.cwd, registry, extensions)
        }
    });
    if !queued {
        return json!({});
    }
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": format!("Local workload queue: run this finite build/verify/E2E step through {} -- command [args]. \
             For a compound check, pass bash -lc with the original check quoted as one argument. \
             Keep git/publish/deploy steps separate. Preserve the project's checks and normal approvals; \
             do not modify repository files just to apply this machine-local budget.", shell_entry(entry).unwrap_or_else(|_| "devq".into()))
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_hint_quotes_the_installed_path_as_one_shell_word() {
        let payload = json!({"tool_name":"Bash","tool_input":{"command":"cargo test"}});
        let path = Path::new("/tools/work & Joe's $HOME/devq");
        let result = pre_tool_use(&payload, &Registry::default(), path);
        let reason = result["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        let entry = reason
            .split_once("through ")
            .unwrap()
            .1
            .split_once(" -- command")
            .unwrap()
            .0;
        assert_eq!(
            commands::literal_words(entry).unwrap(),
            [path.to_str().unwrap()]
        );
        assert!(entry.starts_with('\'') && entry.ends_with('\''));
    }

    #[test]
    fn missing_command_does_not_trigger_a_decision() {
        let payload = json!({"tool_name":"exec_command", "tool_input":{}});
        assert_eq!(
            pre_tool_use(&payload, &Registry::default(), Path::new("devq")),
            json!({})
        );
    }

    #[test]
    fn shell_protocol_preserves_command_precedence_and_absolute_working_directory() {
        for (name, field) in [
            ("Bash", "command"),
            ("bash", "command"),
            ("exec_command", "cmd"),
        ] {
            let mut payload =
                json!({"tool_name":name, "tool_input":{(field):"cargo test"}, "cwd":"/repo"});
            let request = decode_pre_tool_use(&payload).unwrap();
            assert_eq!(request.cwd, Path::new("/repo"));
            assert_eq!(request.command, "cargo test");
            let response = pre_tool_use(&payload, &Registry::default(), Path::new("/tools/devq"));
            let decision = &response["hookSpecificOutput"];
            assert_eq!(decision["hookEventName"], "PreToolUse");
            assert_eq!(decision["permissionDecision"], "deny");
            assert!(decision["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("/tools/devq --"));
            payload["cwd"] = json!("relative");
            payload["tool_input"] = json!({"command":"git status","cmd":"cargo test"});
            let request = decode_pre_tool_use(&payload).unwrap();
            assert_eq!(request.cwd, Path::new("."));
            assert_eq!(request.command, "git status");
            assert_eq!(
                pre_tool_use(&payload, &Registry::default(), Path::new("devq")),
                json!({})
            );
        }
    }
}
