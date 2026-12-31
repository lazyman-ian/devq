//! The two queue protocols share history keys, configuration and forecasting.
//! A forecast is computed once outside the gate. It is never stored in the queue.
use super::{adapters::Prepared, plan::Options};
use crate::{
    scheduler::{AdmissionPlan, Forecast, Limits},
    Job, Policy,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::path::Path;

pub(super) struct Estimate {
    pub policy: Policy,
    pub job: Job,
    pub phases: Vec<(u64, u64, usize)>,
    pub need: u64,
    pub capacity: u32,
    pub ceiling: u32,
    pub reserve: u64,
    pub cold: bool,
    pub admission: AdmissionPlan,
}

impl Estimate {
    pub fn new(root: &Path, opts: &Options<'_>, prepared: &Prepared) -> Result<Self> {
        let policy = Policy::load()?;
        let plan = &prepared.plan;
        let b = plan.budget.as_ref().expect("budgeted launch");
        let mut job = Job::forecast(
            &policy,
            root,
            opts.args,
            opts.mode,
            plan.automatic,
            crate::Resolved {
                kind: prepared.kind.clone(),
                effects: prepared.effects.clone(),
                requirements: prepared.builtin.clone(),
                pressure: plan.pressure,
            },
        )?;
        let capacity = policy.adaptive["pool_cores"].as_u64().unwrap() as u32;
        let reserve = policy.cfg["reserve_mib"].as_u64().unwrap();
        // Environment hints may tighten a limit, but never skip admission.
        let hint = std::env::var("DEV_LIMIT_WORKERS")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(u32::MAX);
        let ceiling = b.max.min(job.workers as u32).min(hint);
        ensure!(b.min <= ceiling, "budget exceeds worker limit");
        job.workers = ceiling as usize;
        let need = b.mib.max(job.plan["need"].as_u64().unwrap_or_default());
        let cold = plan.automatic
            && job.plan["forecast"]["complete"]
                .as_u64()
                .unwrap_or_default()
                < policy.cfg["min_samples"].as_u64().unwrap();
        let phases = job.plan["forecast"]
            .get("phases")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let admission = AdmissionPlan {
            forecast: Forecast::from_plan(&job.plan, &policy.adaptive),
            limits: Limits::from_policy(&policy.adaptive),
            workers: ceiling as usize,
            need,
        };
        Ok(Self {
            policy,
            job,
            phases,
            capacity,
            ceiling,
            need,
            reserve,
            cold,
            admission,
        })
    }
    pub fn preview(&self, opts: &Options<'_>, mut view: Value) -> Result<i32> {
        let mut info = self.job.explain(opts.args, &self.policy);
        info.as_object_mut()
            .unwrap()
            .append(view.as_object_mut().unwrap());
        info["request_mib"] = json!(self.need);
        info["reserve_mib"] = json!(self.reserve);
        if let Some(ms) = opts.timeout {
            info["max_wait_ms"] = json!(ms);
        }
        if !opts.trace {
            info.as_object_mut().unwrap().remove("rule_trace");
        }

        crate::status::decision(&info, opts.human)
    }
}
