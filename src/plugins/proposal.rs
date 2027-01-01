//! Fixture-only policy experiment. A proposal can describe a different set
//! of scopes, but the caller never receives a replacement LockPlan.
use super::{valid_marker, valid_name, Effects, MAX_BYTES, VERSION};
use crate::commands::{
    self,
    package::{locate, Invocation},
    LockPlan, MachineRule,
};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    name: String,
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    id: String,
    #[serde(rename = "match")]
    selector: Selector,
    require: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selector {
    manager: String,
    script: String,
    marker: String,
}

fn parse(bytes: &[u8]) -> Result<Bundle> {
    ensure!(
        bytes.len() <= MAX_BYTES as usize,
        "candidate exceeds 64 KiB"
    );
    let bundle: Bundle = serde_json::from_slice(bytes)?;
    ensure!(bundle.version == VERSION, "unsupported candidate version");
    ensure!(valid_name(&bundle.name), "invalid candidate name");
    ensure!(!bundle.rules.is_empty(), "empty candidate rules");
    let mut ids = HashSet::new();
    for rule in &bundle.rules {
        ensure!(
            valid_name(&rule.id) && ids.insert(&rule.id),
            "invalid or repeated rule ID"
        );
        ensure!(rule.require == "shared-service", "unsupported requirement");
        let selector = &rule.selector;
        ensure!(selector.manager == "pnpm", "unsupported manager");
        ensure!(valid_marker(&selector.marker), "invalid marker");
        let script = selector.script.as_bytes();
        ensure!(
            script.len() <= 64
                && script.first().is_some_and(u8::is_ascii_alphanumeric)
                && script
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(b)),
            "invalid script name"
        );
    }
    Ok(bundle)
}

#[derive(Clone, Copy)]
enum Role {
    Script,
    Filter,
    Operand,
}

// Replacing a legacy match needs explicit opt-in from the fixture host.
// A document alone cannot erase an existing built-in requirement.
pub(crate) struct Trial<'a> {
    pub document: &'a [u8],
    pub scripts: &'a [&'a str],
    pub operand: Option<&'a str>,
}

impl<'a> Trial<'a> {
    pub fn example(document: &'a [u8]) -> Self {
        Self {
            document,
            scripts: &[],
            operand: None,
        }
    }
}

struct InvocationFacts<'a> {
    argv: &'a [String],
    effects: &'a Effects,
    forced: bool,
    operand: Option<&'a str>,
}

struct Proposal<'a> {
    role: Role,
    index: usize,
    ids: Vec<&'a str>,
}

// Match a single unambiguous token. Returning an explanation of why the
// trial abstained is deliberately distinct from predicting no locks.
fn evaluate<'a>(
    bundle: &'a Bundle,
    facts: &InvocationFacts<'_>,
) -> Result<Proposal<'a>, &'static str> {
    if facts.forced {
        return Err("forced");
    }
    let [program, args @ ..] = facts.argv else {
        return Err("unsupported");
    };
    let declared = |name: &str| bundle.rules.iter().any(|r| r.selector.script == name);
    let (role, index) = match locate(program, args, declared) {
        Invocation::Script(_, []) => (Role::Script, args.len()),
        Invocation::Other if matches!(args, [flag, _, _] if flag == "--filter") => {
            (Role::Filter, 2)
        }
        Invocation::Unknown if program == "/usr/bin/true" && args.len() == 1 => (Role::Operand, 1),
        _ => return Err("unsupported"),
    };
    let token = &facts.argv[index];
    if !declared(token) || (!matches!(role, Role::Script) && facts.operand != Some(token.as_str()))
    {
        return Err("not-covered");
    }

    // The registry has already checked the marker files. The existence of a
    // different isolation rule is not evidence for this declaration.
    // Plain data positions can also be compared in an unrelated directory.
    let ids: Vec<_> = bundle
        .rules
        .iter()
        .filter(|r| {
            r.selector.script == *token
                && if facts.effects.isolated_ports {
                    facts.effects.port_markers.contains(&r.selector.marker)
                } else {
                    !matches!(role, Role::Script)
                }
        })
        .map(|r| r.id.as_str())
        .collect();
    if ids.is_empty() {
        return Err("marker-mismatch");
    }
    Ok(Proposal { role, index, ids })
}

pub(crate) fn shadow(
    trial: Trial<'_>,
    args: &[String],
    kind: &str,
    mode: Option<&str>,
    cwd: &Path,
    effects: &Effects,
    actual: &LockPlan,
) -> Result<Value> {
    let bundle = parse(trial.document)?;
    let facts = InvocationFacts {
        argv: args,
        effects,
        operand: trial.operand,
        forced: mode == Some("--exclusive")
            || !matches!(kind, "project" | "other")
            || actual
                .machine_rule
                .is_some_and(|rule| rule != MachineRule::SharedService),
    };
    let report = |reason: &str, ids: &[&str], names: &[String]| {
        let scopes = |locks: &[String]| {
            locks
                .iter()
                .map(|n| commands::lock_scope(n))
                .collect::<Vec<_>>()
        };
        json!({
            "covered": !ids.is_empty(), "reason": reason, "rule_ids": ids,
            "actual": scopes(&actual.names), "candidate": scopes(names),
            "changed": names != actual.names,
        })
    };
    let proposal = match evaluate(&bundle, &facts) {
        Ok(p) => p,
        Err(reason) => return Ok(report(reason, &[], &actual.names)),
    };

    // Re-evaluate every residual requirement without the one classified
    // token. Never remove a whole category from the legacy lock plan.
    let mut masked = args.to_vec();
    if !matches!(proposal.role, Role::Script)
        || trial.scripts.contains(&args[proposal.index].as_str())
    {
        masked[proposal.index].clear();
    }
    let mut candidate = commands::exclusive_locks(&masked, kind, mode, cwd, effects);
    let reason = match proposal.role {
        Role::Operand => "operand",
        Role::Filter => "filter-value",
        Role::Script => {
            let Some(root) = commands::command_worktree(&args.join(" "), cwd) else {
                return Ok(report("not-covered", &[], &actual.names));
            };
            let name = commands::worktree_lock(&root);
            if !candidate.names.contains(&name) {
                candidate.names.insert(0, name);
            }
            "script"
        }
    };
    Ok(report(reason, &proposal.ids, &candidate.names))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn sample() -> Value {
        json!({"version": 4, "name": "example-checks", "rules": [{
            "id": "sample", "match": {"manager": "pnpm", "script": "test:quota", "marker": "tools/ports.mjs"},
            "require": "shared-service"
        }]})
    }

    #[test]
    fn reject_invalid_bundle() {
        let mut bytes = sample().to_string().into_bytes();
        bytes.resize(65536, b' ');
        assert!(parse(&bytes).is_ok());
        bytes.push(b' ');
        assert!(parse(&bytes).is_err());
        let mut duplicate = sample();
        let first = duplicate["rules"][0].clone();
        duplicate["rules"].as_array_mut().unwrap().push(first);
        assert!(parse(duplicate.to_string().as_bytes()).is_err());
        for (path, invalid) in [
            ("/version", json!(1)),
            ("/version", json!(2)),
            ("/name", json!("invalid/name")),
            ("/rules", json!([])),
            ("/rules/0/id", json!("?")),
            ("/rules/0/match/script", json!("!shell")),
            ("/rules/0/match/script", json!("x".repeat(65))),
            ("/rules/0/match/manager", json!("npm")),
            ("/rules/0/match/marker", json!("../../outside")),
            ("/rules/0/require", json!("grant")),
        ] {
            let mut source = sample();
            *source.pointer_mut(path).unwrap() = invalid;
            assert!(parse(source.to_string().as_bytes()).is_err(), "{path}");
        }
        for pointer in ["", "/rules/0", "/rules/0/match"] {
            let mut source = sample();
            source.pointer_mut(pointer).unwrap()["unknown"] = json!(true);
            assert!(parse(source.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn requires_matching_capability() {
        let dir = tempdir().unwrap();
        let cwd = dir.path();
        fs::create_dir(cwd.join(".git")).unwrap();
        fs::create_dir(cwd.join("tools")).unwrap();
        fs::write(cwd.join("tools/ports.mjs"), "").unwrap();
        fs::write(cwd.join("other.mjs"), "").unwrap();
        let args = ["pnpm", "run", "test:quota"].map(String::from);
        let mut effects = Effects {
            isolated_ports: true,
            port_markers: vec!["other.mjs".into()],
            ..Default::default()
        };
        let old = commands::exclusive_locks(&args, "project", None, cwd, &effects);
        let check = |effects: &Effects| {
            shadow(
                Trial::example(sample().to_string().as_bytes()),
                &args,
                "project",
                None,
                cwd,
                effects,
                &old,
            )
            .unwrap()
        };
        let mismatch = check(&effects);
        assert_eq!(mismatch["reason"], "marker-mismatch");
        assert_eq!(mismatch["candidate"], mismatch["actual"]);
        effects.port_markers.push("tools/ports.mjs".into());
        let proposal = check(&effects);
        assert_eq!(proposal["rule_ids"], json!(["sample"]));
        // No compiled-in pattern recognizes the example. The proposal
        // must derive its lock independently and never mutate the old plan.
        assert_eq!(proposal["actual"], json!([]));
        assert_eq!(proposal["candidate"], json!(["worktree"]));
        assert_eq!(proposal["changed"], true);
        assert!(old.names.is_empty());
        assert!(!proposal.to_string().contains("ports.mjs"));
    }

    #[test]
    fn unknown_preserves_legacy() {
        let dir = tempdir().unwrap();
        let cwd = dir.path();
        let effects = Effects::default();
        for line in [
            "pnpm --filter",
            "pnpm --filter ...web test:quota",
            "pnpm --other run test:quota",
            "pnpm run test:quota -- --config custom.ts",
            "pnpm exec -- vitest run",
            "pnpm -C $target test:quota",
            "bash -lc pnpm run test:quota && playwright test --ui",
            "env pnpm run test:quota",
            "/tmp/true test:quota",
            "pnpm list test:quota",
        ] {
            let args: Vec<_> = line.split_whitespace().map(String::from).collect();
            let old = commands::exclusive_locks(&args, "project", None, cwd, &effects);
            let result = shadow(
                Trial::example(sample().to_string().as_bytes()),
                &args,
                "project",
                None,
                cwd,
                &effects,
                &old,
            )
            .unwrap();
            assert_eq!(result["covered"], false, "{line}");
            assert_eq!(result["changed"], false, "{line}");
            assert_eq!(result["actual"], result["candidate"], "{line}");
        }
    }
}
