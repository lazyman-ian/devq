//! Feed the terminal from a single atomic snapshot. Never join the queue to inspect it.
use super::{
    state::{Entry, Store},
    Access,
};
use crate::{commands, host, monotonic, status};
use anyhow::Result;
use serde_json::json;
use std::path::Path;

pub(super) fn now_ms() -> u64 {
    (monotonic() * 1000.) as u64
}

fn label(row: &Entry) -> &str {
    if commands::summary::valid(&row.command) {
        &row.command
    } else {
        "command"
    }
}

pub(super) fn show(root: &Path, store: &Store<'_>, profile: &str, flags: &[String]) -> Result<i32> {
    let policy = crate::Policy::load()?;
    status::show_from(root, flags, |mut v, snap| {
        let state = store.read()?;
        state.verify(profile)?;
        let (cores, ram) = host::capacity();
        let capacity = policy.adaptive["pool_cores"].as_u64().unwrap() as u32;
        let reserve = policy.cfg["reserve_mib"].as_u64().unwrap();
        status::host_view(&mut v, cores, Some(ram), snap);
        let now = now_ms();
        let age = |row: &Entry| row.since_ms.and_then(|start| now.checked_sub(start));
        let mut cpu = 0u32;
        let mut memory = 0u64;
        let mut jobs = Vec::new();
        for row in &state.active {
            let (workers, mib) = row.reservation();
            cpu = cpu.saturating_add(workers);
            memory = memory.saturating_add(mib);
            jobs.push(
                json!({"slot":row.id, "command":label(row), "elapsed_ms":age(row),
                "workers":row.plan.budget.as_ref().map(|_|row.workers),
                "reserved_cores":workers, "reserved_mib":mib}),
            );
        }
        let room = capacity.saturating_sub(cpu);
        let free = snap.map(|(n, _)| n.saturating_sub(reserve).saturating_sub(memory));
        let mut waiting = Vec::new();
        for row in &state.waiting {
            let budget = row.plan.budget.as_ref();
            let reason = match row.reason() {
                r @ ("lock" | "turn" | "quota" | "reserved" | "cpu-wait" | "headroom"
                | "sample" | "pressure") => r,
                _ => "unknown",
            };
            waiting.push(
                json!({"command":label(row), "wait_ms":age(row), "reason":reason,
                "required_cores":budget.map(|b| b.min), "request_mib":budget.map(|b| b.mib),
                "room_cores":room, "room_mib":free}),
            );
        }
        v["generation"] = json!(state.generation);
        v["revision"] = json!(state.revision);
        v["workers"] = json!(policy.workers);
        v["admitting"] = json!(status::held(&root.join("gate")));
        v["machine_lock"] = json!(state
            .active
            .iter()
            .any(|e| e.plan.locks.get("machine") == Some(&Access::Exclusive)));
        v["machine_shared"] = json!(state
            .active
            .iter()
            .any(|e| e.plan.locks.get("machine") == Some(&Access::Shared)));
        for (scope, _) in commands::mobile::SCOPES {
            v["mobile_locks"][scope] = json!(state.active.iter().any(|e| e
                .plan
                .locks
                .get(&format!("mobile:{scope}"))
                == Some(&Access::Exclusive)));
        }
        v["devices_busy"] = json!(state
            .active
            .iter()
            .any(|e| e.plan.locks.contains_key("devices")));
        v["pool"] = json!({"busy":jobs.len(), "cores":cores, "ram_mib":ram, "reserved_cores":cpu});
        v["pool"]["jobs"] = jobs.into();
        v["reserved_mib"] = json!(memory);
        v["reserve_mib"] = json!(reserve);
        v["room_cores"] = json!(room);
        v["room_mib"] = json!(free);
        v["waiting"] = json!({"count":waiting.len()});
        v["waiting"]["jobs"] = waiting.into();
        Ok(v)
    })
}
