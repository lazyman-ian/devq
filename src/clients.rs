//! Client protocol adapters. Normalize shell requests before inspecting the
//! command. A client that shares a protocol also shares its response format.
use crate::{commands, plugins::Registry};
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

pub fn pre_tool_use(payload: &Value, registry: &Registry, entry: &Path) -> Value {
    let queued = decode_pre_tool_use(payload)
        .is_some_and(|request| commands::requires_queue(request.command, request.cwd, registry));
    if !queued {
        return json!({});
    }
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": format!("Local workload queue: run this finite build/verify/E2E step through {} -- command [args]. \
             For a compound check, pass bash -lc with the original check quoted as one argument. \
             Keep git/publish/deploy steps separate. Preserve the project's checks and normal approvals; \
             do not modify repository files just to apply this machine-local budget.", entry.display())
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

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
