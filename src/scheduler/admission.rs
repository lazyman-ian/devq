//! One admission decision from a fixed observation. No clocks, file handles,
//! process lookups or writes to history. A grant still needs publication.
use super::{
    waiters::{Reason, Turn},
    RECHECK,
};
use serde_json::Value as V;

#[derive(Default, Debug, PartialEq)]
pub struct Usage {
    pub active: usize,
    pub quarters: usize,
    pub mib: u64,
    pub(super) starting: usize,
}

impl Usage {
    pub fn room_mib(&self, available: u64, reserve: u64) -> u64 {
        available.saturating_sub(reserve).saturating_sub(self.mib)
    }
}

pub(crate) struct Limits {
    pub cores: usize,
    pub pool: usize,
    ram: u64,
    busy: f64,
    reduce: f64,
}
impl Limits {
    pub fn from_policy(policy: &V) -> Self {
        Self {
            cores: policy["cores"].as_u64().unwrap() as usize,
            pool: policy["pool_cores"].as_u64().unwrap() as usize,
            ram: policy["ram_mib"].as_u64().unwrap(),
            busy: policy["busy_at"].as_f64().unwrap(),
            reduce: policy["reduce_at"].as_f64().unwrap(),
        }
    }
}

pub(super) struct Sample<'a> {
    cpu: Option<f64>,
    thermal: Option<&'a str>,
    memory: Option<&'a str>,
    swap: bool,
}

impl<'a> Sample<'a> {
    pub fn new(metrics: &'a V, swap: bool) -> Self {
        Self {
            cpu: metrics["cpu_pct"].as_f64(),
            thermal: metrics["thermal"].as_str(),
            memory: metrics["memory"].as_str(),
            swap,
        }
    }

    fn busy(&self, limits: &Limits) -> bool {
        self.thermal == Some("critical") || self.cpu.is_some_and(|x| x >= limits.busy)
    }

    fn pressure_limited(&self) -> bool {
        self.thermal == Some("serious") || self.thermal.is_none() || self.cpu.is_none()
    }

    // Live CPU includes current jobs. Only recent starts need an extra
    // allowance until a full sample can reflect them.
    pub fn cpu_room(&self, limits: &Limits, used: &Usage) -> usize {
        if self.busy(limits) {
            return 0;
        }
        let live =
            ((limits.busy - self.cpu.unwrap_or(0.)) * limits.cores as f64 / 100.).floor() as usize;
        limits.pool.saturating_sub(used.quarters.div_ceil(4)).min(
            live.saturating_sub(used.starting)
                .max(usize::from(used.active == 0)),
        )
    }
}

// Convert the history payload once. The CLI and retries use the same curve.
pub(crate) struct Forecast {
    mean: f64,
    peak: f64,
    scaled: Option<usize>,
    burst_workers: Option<usize>,
    memory_workers: usize,
    short_cpu_target: Option<usize>,
}

impl Forecast {
    pub(crate) fn from_plan(plan: &V, policy: &V) -> Self {
        let pressure_pool = (plan["pressure_test"] == true)
            .then(|| policy["pool_cores"].as_u64().unwrap() as usize);
        let mut forecast = Self::new(&plan["forecast"], pressure_pool);
        if pressure_pool.is_none() {
            forecast.short_cpu_target = plan["short_cpu_trial"]["required_cores"]
                .as_u64()
                .map(|n| n as usize);
        }
        forecast
    }

    pub(crate) fn new(forecast: &V, pressure_pool: Option<usize>) -> Self {
        if let Some(pool) = pressure_pool {
            return Self {
                mean: pool as f64,
                peak: pool as f64,
                scaled: None,
                burst_workers: None,
                memory_workers: 0,
                short_cpu_target: None,
            };
        }
        let extra = forecast["demand_cores"].as_f64().unwrap_or_default();
        let mean = forecast["cpu_cores"]
            .as_f64()
            .unwrap_or(extra)
            .max(forecast["retry_cores"].as_f64().unwrap_or_default())
            .max(1.);
        Self {
            mean,
            peak: mean.max(extra),
            scaled: forecast["scaled_workers"]
                .as_u64()
                .map(|n| n.max(1) as usize),
            burst_workers: forecast["burst_workers"].as_u64().map(|n| n as usize),
            memory_workers: forecast["memory_workers"].as_u64().unwrap_or(0) as usize,
            short_cpu_target: None,
        }
    }

    pub(crate) fn startup_range(&self) -> (usize, usize) {
        (self.at(0.).required, self.at(2. * RECHECK).required)
    }

    // Fade the burst margin over two baselines, keeping the mean or
    // retry floor until there is evidence for a cheaper worker setting.
    fn at(&self, age: f64) -> Demand {
        let weight = (1. - age / (2. * RECHECK)).clamp(0., 1.) * 0.25;
        let initial = (self.mean + (self.peak - self.mean) * weight).ceil() as usize;
        let required = if age >= RECHECK {
            self.scaled.map_or(initial, |w| initial.min(w))
        } else {
            initial
        };
        Demand {
            required,
            peak: self.peak.ceil() as usize,
            burst_workers: self.burst_workers,
        }
    }
}

#[derive(Clone, Copy)]
struct Demand {
    required: usize,
    peak: usize,
    burst_workers: Option<usize>,
}

fn cpu_budget(
    limits: &Limits,
    sample: &Sample,
    active: bool,
    workers: usize,
    demand: Demand,
    room: usize,
) -> Result<(usize, usize, &'static str), Reason> {
    let heat = sample.thermal;
    let cpu = sample.cpu;
    if sample.busy(limits) {
        return Err(Reason::Busy);
    }
    if room == 0 || demand.required > room && active {
        return Err(Reason::CpuWait);
    }
    let (cap, why) = if sample.pressure_limited() {
        if active {
            return Err(Reason::Pressure);
        }
        (1, "pressure")
    } else if demand.required > room {
        (1, "predicted-cpu")
    } else if heat == Some("fair") || cpu.is_some_and(|x| x >= limits.reduce) {
        (2, "warm")
    } else {
        (workers, "balanced")
    };
    // When using a gap smaller than a known burst, scale cooperative
    // workers from the observed run. Remove this limit at full headroom.
    let (cap, why) = match demand.burst_workers {
        Some(previous) if room < demand.peak && cap > 1 => {
            let share = previous.saturating_mul(room).div_ceil(demand.peak).max(1);
            if share < cap.min(workers).min(room) {
                (share, "burst-share")
            } else {
                (cap, why)
            }
        }
        _ => (cap, why),
    };
    // Keep the empty-pool safeguard for oversized jobs until live feedback.
    let ceiling = if demand.required > room {
        limits.pool
    } else {
        room
    };
    Ok((workers.min(cap).min(room), demand.peak.min(ceiling), why))
}

#[derive(Debug, PartialEq)]
enum Memory {
    Fit,
    Unknown,
    Tight,
    Share(usize),
}

fn memory_budget(
    room: Option<u64>,
    ram: u64,
    pool: usize,
    level: Option<&str>,
    active: bool,
    need: u64,
    cap: usize,
) -> Result<Memory, Reason> {
    if level == Some("critical") {
        return Err(Reason::MemoryCritical);
    }
    if level == Some("warning") && active {
        return Err(Reason::MemoryWarning);
    }
    let Some(room) = room.filter(|_| ram > 0) else {
        return if active {
            Err(Reason::MemoryUnknown)
        } else {
            Ok(Memory::Unknown)
        };
    };
    if room < need {
        Err(Reason::MemoryWait)
    } else if level == Some("warning")
        || room < need.saturating_mul(2)
        || level.is_none() && room < ram / 8
    {
        Ok(Memory::Tight)
    } else {
        // The RSS estimate is for the entire job. Scale parallelism by the
        // share of physical RAM still free after reserves, not RSS per worker.
        let slots = (room / ram.div_ceil(pool as u64)).max(1) as usize;
        if slots < cap {
            Ok(Memory::Share(slots))
        } else {
            Ok(Memory::Fit)
        }
    }
}

pub(crate) struct Plan {
    pub limits: Limits,
    pub forecast: Forecast,
    pub workers: usize,
    pub need: u64,
}

pub(crate) struct Capacity {
    pub active: usize,
    pub free: Option<usize>,
    pub cpu: usize,
    pub pool_room: usize,
    pub mib: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Grant {
    pub number: usize,
    pub workers: usize,
    pub cores: usize,
    pub why: &'static str,
}

pub(super) struct Decision {
    pub required: usize,
    pub outcome: Result<Grant, Reason>,
}

impl Plan {
    // Once the burst margin has faded, an idle host with all usable RAM
    // offers the largest grant this forecast can receive.
    pub(crate) fn fits_idle(&self, minimum: usize, reserve: u64) -> bool {
        let idle = Sample {
            cpu: Some(0.),
            thermal: Some("nominal"),
            memory: Some("normal"),
            swap: false,
        };
        let room = Capacity {
            active: 0,
            free: Some(1),
            cpu: self.limits.pool,
            pool_room: self.limits.pool,
            mib: Some(self.limits.ram.saturating_sub(reserve)),
        };
        self.decide(2. * RECHECK, 0, &idle, &room, &Turn::default())
            .outcome
            .is_ok_and(|grant| grant.workers >= minimum)
    }

    // The foreground table has already resolved lock and quota priority.
    // Keep the CPU trial and historical memory exceptions in one allocator.
    pub(crate) fn foreground(
        &self,
        age: f64,
        cpu_wait_ms: u64,
        metrics: &V,
        room: &Capacity,
        competing: bool,
    ) -> Result<(Grant, usize), &'static str> {
        let turn = Turn::default();
        let decision = self.decide(
            age,
            if competing { 0 } else { cpu_wait_ms },
            &Sample::new(metrics, false),
            room,
            &turn,
        );
        match decision.outcome {
            Ok(grant) => Ok((grant, decision.required)),
            Err(Reason::CpuWait) => Err("cpu-wait"),
            Err(Reason::MemoryWait) => Err("headroom"),
            Err(_) => Err("pressure"),
        }
    }

    pub(super) fn decide(
        &self,
        age: f64,
        cpu_wait_ms: u64,
        sample: &Sample,
        room: &Capacity,
        turn: &Turn,
    ) -> Decision {
        let demand = self.forecast.at(age);
        let ordinary = Decision {
            required: demand.required,
            outcome: self.allocate(age, demand, sample, room, turn),
        };
        // Only relax the live CPU check, and only when it alone prevents
        // admission. Never publish a smaller reservation to other waiters.
        if self.forecast.short_cpu_target != Some(room.cpu)
            || ordinary.outcome != Err(Reason::CpuWait)
            || cpu_wait_ms < super::SHORT_CPU_WAIT_MS
            || demand.required != room.cpu + 1
            || room.pool_room < demand.required
            || room.active == 0
            || turn.reserve.is_some()
            || turn.backfill.is_some()
            || turn.lock_conflict
            || turn.peers > 0
            || !sample.cpu.is_some_and(|cpu| cpu < self.limits.reduce)
            || !matches!(sample.thermal, Some("nominal" | "fair"))
            || sample.memory != Some("normal")
        {
            return ordinary;
        }
        let relaxed = Demand {
            required: room.cpu,
            ..demand
        };
        let Ok(mut grant) = self.allocate(age, relaxed, sample, room, turn) else {
            return ordinary;
        };
        grant.cores = demand.required;
        grant.why = "short-cpu-trial";
        Decision {
            required: relaxed.required,
            outcome: Ok(grant),
        }
    }

    fn allocate(
        &self,
        age: f64,
        demand: Demand,
        sample: &Sample,
        room: &Capacity,
        turn: &Turn,
    ) -> Result<Grant, Reason> {
        let held = turn.reserve.as_ref();
        // Only count waits caused by a peer when the unreserved budget fits.
        let priority_wait = (held.is_some() || turn.lock_conflict)
            && room.free.is_some()
            && !sample.swap
            && room.cpu >= demand.required
            && room.mib.is_some_and(|m| m >= self.need);
        let blocked = |reason| match reason {
            Reason::CpuWait | Reason::MemoryWait | Reason::MemoryUnknown | Reason::Slots
                if priority_wait =>
            {
                Reason::Fairness
            }
            _ => reason,
        };
        let spare = room.cpu.saturating_sub(held.map_or(0, |e| e.cpu));
        let available = room
            .mib
            .map(|m| m.saturating_sub(held.map_or(0, |e| e.mib)));
        let active = room.active > 0 || held.is_some();
        // Bound elastic workers while preserving the measured demand of
        // tools which can start more threads than requested.
        let share = if turn.backfill.is_some() {
            1
        } else {
            spare.div_ceil(1 + turn.peers)
        };
        let reduced = self.forecast.scaled.is_some()
            && age >= RECHECK
            && spare < self.forecast.at(0.).required;
        let fair = share.max(demand.required);
        let ceiling = self
            .workers
            .min(if reduced { demand.required } else { fair });
        let (cap, peak, cpu_reason) =
            cpu_budget(&self.limits, sample, active, ceiling, demand, spare).map_err(blocked)?;
        if sample.swap {
            return Err(Reason::RecentSwapout);
        }
        let memory = memory_budget(
            available,
            self.limits.ram,
            self.limits.pool,
            sample.memory,
            active,
            self.need,
            cap,
        )
        .map_err(blocked)?;
        let number = room.free.ok_or(Reason::Slots)?;
        if turn.lock_conflict
            || (held.is_some() && self.limits.cores.saturating_sub(room.active) <= 1)
        {
            // An empty pool can offer one worker under pressure. If a lock
            // blocks that fallback, preserve the existing slot wait accounting.
            if sample.pressure_limited() && !reduced && memory == Memory::Fit {
                return Err(Reason::Slots);
            }
            return Err(blocked(Reason::Slots));
        }
        let (workers, why) = match memory {
            Memory::Unknown => (1, "memory-unknown"),
            Memory::Tight => (1, "memory-tight"),
            Memory::Share(slots)
                if available.is_some_and(|m| m >= self.need.saturating_mul(3))
                    && self.forecast.memory_workers > slots =>
            {
                (self.forecast.memory_workers.min(cap), "measured-memory")
            }
            Memory::Share(slots) => (slots, "memory-share"),
            Memory::Fit if reduced => (cap, "scaled-history"),
            Memory::Fit if cpu_reason == "balanced" && cap < self.workers.min(spare) => {
                (cap, "fair-share")
            }
            Memory::Fit => (cap, cpu_reason),
        };
        // History can predate a smaller pool. Apply the same ceiling to
        // scaled and ordinary starts. Live feedback can still raise a claim.
        let cores = if reduced {
            demand.required
        } else if turn.peers > 0 || turn.backfill.is_some() {
            peak.min(fair)
        } else {
            peak
        }
        .max(workers)
        .min(self.limits.pool);
        Ok(Grant {
            number,
            workers,
            cores,
            why,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn limits(cores: usize, pool: usize) -> Limits {
        Limits {
            cores,
            pool,
            ram: 8192,
            busy: 85.,
            reduce: 70.,
        }
    }

    #[test]
    fn burst_margin_decays_without_discounting_the_mean_or_a_retry() {
        let mut f = json!({"cpu_cores":4.313,"demand_cores":13.9375});
        let p = limits(18, 15);
        let metrics = json!({"cpu_pct":40,"thermal":"nominal"});
        let m = Sample::new(&metrics, false);
        let calc = |age, room| cpu_budget(&p, &m, true, 2, Forecast::new(&f, None).at(age), room);
        assert_eq!(calc(0., 7), Ok((2, 7, "balanced")));
        assert_eq!(calc(0., 5), Err(Reason::CpuWait));
        assert_eq!(calc(4., 5), Ok((2, 5, "balanced")));
        assert_eq!(calc(60., 4), Err(Reason::CpuWait));
        f["burst_workers"] = json!(2);
        let burst = Forecast::new(&f, None).at(5.);
        assert_eq!(
            cpu_budget(&p, &m, true, 12, burst, 5),
            Ok((1, 5, "burst-share"))
        );
        assert_eq!(
            cpu_budget(&p, &m, true, 12, burst, 8),
            Ok((2, 8, "burst-share"))
        );
        assert_eq!(
            cpu_budget(&p, &m, true, 12, burst, 14),
            Ok((12, 14, "balanced"))
        );
        f["retry_cores"] = json!(13.9375);
        assert_eq!(Forecast::new(&f, None).at(60.).required, 14);
    }

    #[test]
    fn caps_track_load_forecast_and_unobserved_starts() {
        let p = limits(16, 13);
        let mut metrics = json!({"cpu_pct":10,"thermal":"nominal","memory":"normal"});
        let empty = Usage::default();
        let mut used = Usage {
            active: 2,
            quarters: 32,
            starting: 8,
            mib: 0,
        };
        let budget = |m: &V, u: &Usage, w: usize, f: &V| {
            let sample = Sample::new(m, false);
            cpu_budget(
                &p,
                &sample,
                u.active > 0,
                w,
                Forecast::new(f, None).at(0.),
                sample.cpu_room(&p, u),
            )
        };
        let calc = |m: &V, u: &Usage, d: f64| budget(m, u, 6, &json!({"cpu_cores":d}));
        assert_eq!(calc(&metrics, &empty, 0.), Ok((6, 1, "balanced")));
        let retry = json!({"demand_cores":3.95});
        assert_eq!(budget(&metrics, &used, 1, &retry), Ok((1, 4, "balanced")));
        used.starting += 1;
        assert_eq!(budget(&metrics, &used, 1, &retry), Err(Reason::CpuWait));
        used.starting -= 1;
        assert_eq!(calc(&metrics, &used, 1.1), Ok((4, 2, "balanced")));
        assert_eq!(calc(&metrics, &used, 4.1), Err(Reason::CpuWait));
        used.starting = 0;
        assert_eq!(calc(&metrics, &used, 4.1), Ok((5, 5, "balanced")));
        assert_eq!(calc(&metrics, &empty, 40.), Ok((1, 13, "predicted-cpu")));
        metrics["cpu_pct"] = json!(70);
        assert_eq!(calc(&metrics, &empty, 1.), Ok((2, 1, "warm")));
        metrics["cpu_pct"] = json!(84);
        assert_eq!(calc(&metrics, &empty, 1.).unwrap().0, 1);
        assert_eq!(calc(&metrics, &used, 1.), Err(Reason::CpuWait));
        metrics["cpu_pct"] = json!(85);
        assert_eq!(calc(&metrics, &empty, 0.), Err(Reason::Busy));
        metrics["cpu_pct"] = V::Null;
        assert_eq!(calc(&metrics, &empty, 0.), Ok((1, 1, "pressure")));
        assert_eq!(calc(&metrics, &used, 0.), Err(Reason::Pressure));
        metrics["cpu_pct"] = json!(5);
        for (heat, cap) in [("fair", 2), ("serious", 1), ("critical", 0)] {
            metrics["thermal"] = json!(heat);
            assert_eq!(calc(&metrics, &empty, 0.).map_or(0, |v| v.0), cap);
        }
    }

    #[test]
    fn empty_pool_pressure_keeps_lock_waits_out_of_fairness_time() {
        let plan = Plan {
            limits: limits(8, 6),
            forecast: Forecast::new(&json!({}), None),
            workers: 4,
            need: 512,
        };
        let room = Capacity {
            active: 0,
            free: Some(1),
            cpu: 6,
            pool_room: 6,
            mib: Some(8192),
        };
        let conflict = Turn {
            lock_conflict: true,
            ..Turn::default()
        };
        for (cpu, thermal, reason) in [
            (None, Some("nominal"), Reason::Slots),
            (Some(5.), None, Reason::Slots),
            (Some(5.), Some("serious"), Reason::Slots),
            (Some(5.), Some("nominal"), Reason::Fairness),
        ] {
            let sample = Sample {
                cpu,
                thermal,
                memory: Some("normal"),
                swap: false,
            };
            assert_eq!(
                plan.decide(0., 0, &sample, &room, &conflict).outcome,
                Err(reason)
            );
        }
    }

    #[test]
    fn short_trial_only_changes_a_one_core_live_deficit_after_cpu_wait() {
        let mut plan = Plan {
            limits: limits(12, 10),
            forecast: Forecast::new(&json!({"cpu_cores":6.64}), None),
            workers: 8,
            need: 512,
        };
        let mut room = Capacity {
            active: 1,
            free: Some(2),
            cpu: 6,
            pool_room: 7,
            mib: Some(8000),
        };
        let mut sample = Sample {
            cpu: Some(30.),
            thermal: Some("nominal"),
            memory: Some("normal"),
            swap: false,
        };
        let mut turn = Turn::default();
        let wait = super::super::SHORT_CPU_WAIT_MS;
        let check =
            |p: &Plan, waited, s: &Sample, r: &Capacity, t: &Turn| p.decide(300., waited, s, r, t);
        let blocked = |d: Decision| {
            assert_eq!(d.required, 7);
            assert_eq!(d.outcome, Err(Reason::CpuWait));
        };
        blocked(check(&plan, wait, &sample, &room, &turn));
        plan.forecast.short_cpu_target = Some(6);
        blocked(check(&plan, wait - 1, &sample, &room, &turn));
        let trial = check(&plan, wait, &sample, &room, &turn);
        assert_eq!(trial.required, 6);
        assert_eq!(
            trial.outcome,
            Ok(Grant {
                number: 2,
                workers: 6,
                cores: 7,
                why: "short-cpu-trial"
            })
        );
        room.cpu = 7;
        assert_eq!(
            check(&plan, wait, &sample, &room, &turn)
                .outcome
                .unwrap()
                .why,
            "balanced"
        );
        room.cpu = 5;
        blocked(check(&plan, wait, &sample, &room, &turn));
        room.cpu = 6;
        room.pool_room = 6;
        blocked(check(&plan, wait, &sample, &room, &turn));
        room.pool_room = 7;
        room.free = None;
        blocked(check(&plan, wait, &sample, &room, &turn));
        room.free = Some(2);
        for mib in [None, Some(511)] {
            room.mib = mib;
            blocked(check(&plan, wait, &sample, &room, &turn));
        }
        room.mib = Some(8000);
        for level in [None, Some("warning"), Some("critical")] {
            sample.memory = level;
            blocked(check(&plan, wait, &sample, &room, &turn));
        }
        sample.memory = Some("normal");
        sample.swap = true;
        blocked(check(&plan, wait, &sample, &room, &turn));
        sample.swap = false;
        for cpu in [None, Some(70.)] {
            sample.cpu = cpu;
            blocked(check(&plan, wait, &sample, &room, &turn));
        }
        sample.cpu = Some(90.);
        assert_eq!(
            check(&plan, wait, &sample, &room, &turn).outcome,
            Err(Reason::Busy)
        );
        sample.cpu = Some(30.);
        for level in [None, Some("serious")] {
            sample.thermal = level;
            blocked(check(&plan, wait, &sample, &room, &turn));
        }
        sample.thermal = Some("fair");
        assert_eq!(
            check(&plan, wait, &sample, &room, &turn)
                .outcome
                .unwrap()
                .workers,
            2
        );
        turn.lock_conflict = true;
        blocked(check(&plan, wait, &sample, &room, &turn));
        turn.lock_conflict = false;
        turn.backfill = Some(100);
        blocked(check(&plan, wait, &sample, &room, &turn));
        turn.backfill = None;
        turn.peers = 1;
        blocked(check(&plan, wait, &sample, &room, &turn));
    }

    #[test]
    fn replay_limits_each_start_and_distinguishes_wait_causes() {
        let plan = Plan {
            limits: limits(8, 6),
            forecast: Forecast::new(
                &json!({"cpu_cores": 4.8, "scaled_workers": 2, "memory_workers": 5}),
                None,
            ),
            workers: 4,
            need: 512,
        };
        let mut sample = Sample {
            cpu: Some(10.),
            thermal: Some("nominal"),
            memory: Some("normal"),
            swap: false,
        };
        let mut room = Capacity {
            active: 1,
            free: Some(2),
            cpu: 3,
            pool_room: 3,
            mib: Some(2048),
        };
        let mut turn = Turn::default();
        let decide = |age, sample: &Sample, room: &Capacity, turn: &Turn| {
            plan.decide(age, 0, sample, room, turn).outcome
        };
        assert_eq!(decide(1.99, &sample, &room, &turn), Err(Reason::CpuWait));
        assert_eq!(
            decide(2., &sample, &room, &turn),
            Ok(Grant {
                number: 2,
                workers: 2,
                cores: 2,
                why: "measured-memory"
            })
        );
        for age in [0., 2., 4.] {
            for cpu in 0..=6 {
                room.cpu = cpu;
                if let Ok(grant) = decide(age, &sample, &room, &turn) {
                    assert!((1..=plan.workers).contains(&grant.workers));
                    assert!((grant.workers..=cpu).contains(&grant.cores));
                }
            }
        }
        room.cpu = 6;
        turn.lock_conflict = true;
        assert_eq!(decide(4., &sample, &room, &turn), Err(Reason::Fairness));
        sample.swap = true;
        assert_eq!(
            decide(4., &sample, &room, &turn),
            Err(Reason::RecentSwapout)
        );
        sample.swap = false;
        sample.memory = Some("critical");
        assert_eq!(
            decide(4., &sample, &room, &turn),
            Err(Reason::MemoryCritical)
        );
        sample.memory = Some("normal");
        room.free = None;
        assert_eq!(decide(4., &sample, &room, &turn), Err(Reason::Slots));
    }

    #[test]
    fn memory_and_pressure_limit_new_work() {
        let budget = |level, room, active| memory_budget(room, 8192, 8, level, active, 1024, 8);
        assert_eq!(
            budget(Some("critical"), Some(8192), false),
            Err(Reason::MemoryCritical)
        );
        assert_eq!(
            budget(Some("warning"), Some(8192), true),
            Err(Reason::MemoryWarning)
        );
        assert_eq!(
            budget(Some("warning"), Some(8192), false),
            Ok(Memory::Tight)
        );
        assert_eq!(
            memory_budget(Some(3072), 32768, 32, None, true, 1024, 12),
            Ok(Memory::Tight)
        );
        assert_eq!(budget(None, None, false), Ok(Memory::Unknown));
        assert_eq!(budget(None, None, true), Err(Reason::MemoryUnknown));
        assert_eq!(budget(None, Some(1023), true), Err(Reason::MemoryWait));
        assert_eq!(budget(None, Some(1024), true), Ok(Memory::Tight));
        assert_eq!(budget(None, Some(3072), true), Ok(Memory::Share(3)));
        assert_eq!(budget(None, Some(8192), true), Ok(Memory::Fit));
        assert_eq!(
            memory_budget(Some(8192), 0, 8, None, false, 1024, 8),
            Ok(Memory::Unknown)
        );
    }
}
