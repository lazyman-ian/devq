//! Static resource requests. Only the scheduler acquires locks and grants slots.
use super::{
    command_worktree, device_rule, isolated_browser, mobile, private_ports, shared_rules,
    worktree_lock, LockPlan, MachineRule, BROWSER, MACHINE,
};
use crate::plugins::Effects;
use std::path::Path;

#[derive(serde::Serialize, PartialEq, Clone)]
pub(crate) struct Cause {
    rule: MachineRule,
    result: &'static str,
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Requirements {
    pub locks: LockPlan,
    // A port-isolated service is still ineligible for history-based Jest launch.
    pub shared_service_match: bool,
    pub causes: Vec<Cause>,
}

impl Requirements {
    fn record(&mut self, rule: MachineRule, result: &'static str) {
        let cause = Cause { rule, result };
        if !self.causes.contains(&cause) {
            self.causes.push(cause);
        }
    }
}

pub(crate) fn resolve(
    args: &[String],
    kind: &str,
    mode: Option<&str>,
    cwd: &Path,
    effects: &Effects,
    trace: bool,
) -> Requirements {
    let text = args.join(" ");
    let shared = shared_rules(&text).next();
    let mut request = Requirements {
        shared_service_match: shared.is_some(),
        ..Default::default()
    };
    let force = mode == Some("--exclusive");
    // The pre-commit adapter supplies --exclusive internally. Device listing
    // normally runs through the pool without any dedicated resource lock.
    if kind == "git-pre-commit" || (kind == mobile::QUERY && !force) {
        return request;
    }
    let mut device = mobile::lock(kind);
    let compound = kind == "compound"
        && (text.contains("devicectl")
            || (text.contains("xcodebuild")
                && text.contains("-destination")
                && text.contains("test")));
    let mandatory = if force {
        Some(MachineRule::Explicit)
    } else if compound {
        Some(MachineRule::CompoundDevice)
    } else if matches!(kind, "device-e2e" | mobile::DEBUG) {
        Some(device_rule(args))
    } else {
        None
    };
    let initial = match kind {
        "git-pre-push" => Some(MachineRule::GitPush),
        "nested-suite" if !force => Some(MachineRule::NestedSuite),
        _ => mandatory.or(shared),
    };
    if device.is_none() && initial.is_none() {
        return request;
    }
    let root = effects
        .isolated_ports
        .then(|| command_worktree(&text, cwd))
        .flatten();
    let mut effective = initial;
    let mut isolated = None;
    if let Some(root) = root {
        request.locks.names.push(worktree_lock(&root));
        if !force
            && device.is_none()
            && !compound
            && isolated_browser(args, cwd, &root, &effects.port_markers)
        {
            request.locks.names.push(BROWSER.into());
            if trace {
                request.record(MachineRule::Browser, BROWSER);
            }
            return request;
        }
        if mode.is_none() && kind == "device-e2e" && simulator_service_list(args) {
            device = mobile::lock("ios-simulator");
        }
        if kind == "git-pre-push" {
            if trace {
                request.record(MachineRule::GitPush, "worktree");
            }
            return request;
        }
        // Private ports can satisfy a service requirement, never an explicit
        // machine request, compound device or remaining shared service.
        let residual = private_ports().replace_all(&text, "");
        effective = mandatory.or_else(|| shared_rules(&residual).next());
        if trace {
            isolated = Some(residual);
        }
    }
    if let Some(name) = device.filter(|_| !force) {
        request.locks.names.push(name.into());
        if trace {
            request.record(MachineRule::Device, mobile::scope(name).unwrap());
        }
    } else if let Some(rule) = effective {
        request.locks.names.push(MACHINE.into());
        request.locks.machine_rule = Some(rule);
    }
    if trace && (device.is_none() || force) {
        // Trace only the branches that decided the plan. In particular a
        // device launcher's scheme or file name is not another launcher.
        if let Some(rule) = initial
            .filter(|_| mandatory.is_some() || matches!(kind, "git-pre-push" | "nested-suite"))
        {
            request.record(
                rule,
                if effective == initial {
                    "machine"
                } else {
                    "worktree"
                },
            );
        }
        if !matches!(kind, "device-e2e" | mobile::DEBUG) {
            if isolated.is_some() {
                for hit in private_ports().find_iter(&text) {
                    for rule in shared_rules(hit.as_str()) {
                        request.record(rule, "worktree");
                    }
                }
            }
            if mandatory.is_none() && (initial == shared || isolated.is_some()) {
                for rule in shared_rules(isolated.as_deref().unwrap_or(&text)) {
                    request.record(rule, "machine");
                }
            }
        }
        if let Some(rule) = effective {
            request.record(rule, "machine");
        }
    }
    request
}

// Match the original argv, before any launcher stripping or splitting at
// "--". Arbitrary simctl spawn programs still need machine exclusion.
fn simulator_service_list(args: &[String]) -> bool {
    let [launcher, tool, action, id, program, verb] = args else {
        return false;
    };
    if !matches!(launcher.as_str(), "xcrun" | "/usr/bin/xcrun")
        || tool != "simctl"
        || action != "spawn"
        || program != "launchctl"
        || verb != "list"
        || std::env::var_os("DEVELOPER_DIR").is_some()
        || std::env::var_os("TOOLCHAINS").is_some()
    {
        return false;
    }
    id == "booted"
        || (id.len() == 36
            && id.bytes().enumerate().all(|(i, byte)| match i {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            }))
}
