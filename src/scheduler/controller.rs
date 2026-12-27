//! Per-job feedback control. No I/O or clock reads. A claim changes the
//! next admission only, never the number of workers already running.
use super::Claim;

#[derive(Default)]
pub(crate) struct Controller {
    prior: Option<(f64, f64, u64)>,
    cpu: f64,
    last_rate: f64,
    rss: [u64; 3],
    intervals: usize,
    idle: usize,
    growing: bool,
    misses: usize,
    target: Claim,
    pub sustained: f64,
    pub resets: usize,
}

impl Controller {
    pub fn delay_ms(&self, count: usize) -> u64 {
        if self.growing {
            return 500;
        }
        match count {
            0 => 150,
            1..=2 => 1000,
            _ if self.intervals >= 4 && self.idle >= 3 && self.cpu <= 1. => 4000,
            _ => 2000,
        }
    }

    pub fn observe(
        &mut self,
        elapsed: f64,
        seconds: f64,
        mib: u64,
        missing: bool,
        original: Claim,
    ) -> (Claim, Option<f64>) {
        let prior = self.prior.take();
        let (time, before, last_mib) = prior.unwrap_or_default();
        let dt = elapsed - time;
        self.growing = false;
        if missing || !seconds.is_finite() || seconds < before || dt <= 0. {
            self.resets += usize::from(!missing);
            self.misses += 1;
            self.idle = 0;
            if self.misses >= 2 {
                self.intervals = 0;
                self.rss = [0; 3];
                self.last_rate = 0.;
            }
            // Don't turn one disappearing descendant into a full cold start.
            // Protect the last high claim even if it exceeded admission.
            if self.misses == 1 && self.intervals >= 3 {
                self.target.0 += 1;
                self.target.1 += 128;
            } else {
                self.target.0 = self.target.0.max(original.0);
                self.target.1 = self.target.1.max(original.1);
            }
            self.target.1 = self.target.1.max(mib.div_ceil(4).div_ceil(128) * 128);
            return (self.target, None);
        }

        self.prior = Some((elapsed, seconds, mib));
        if prior.is_none() && self.misses > 0 {
            // Re-establish the counter baseline without producing a fictitious
            // interval or releasing anything across a gap.
            self.target.1 = self.target.1.max(mib.div_ceil(4).div_ceil(128) * 128);
            return (self.target, None);
        }
        self.misses = 0;
        let rate = (seconds - before) / dt;
        let rise = mib.saturating_sub(last_mib);
        self.growing = rise >= 128 && rise >= last_mib.div_ceil(8);
        let growth = if self.growing {
            ((rise as f64 / dt).ceil() as u64).min(mib)
        } else {
            0
        };
        let mut high = mib;
        if prior.is_some() {
            // Asymmetric EWMA, with a one-interval hold for bursty jobs.
            // Use elapsed time because the observation cadence varies.
            const HALF_LIFE: f64 = 2.;
            let decayed = rate + (self.cpu - rate) * (-dt / HALF_LIFE).exp2();
            self.cpu = rate.max(self.last_rate).max(decayed);
            self.sustained = self.sustained.max(self.last_rate.min(rate));
            self.last_rate = rate;
            self.idle = if rate <= 1. { self.idle + 1 } else { 0 };
            self.rss[self.intervals % 3] = mib;
            self.intervals += 1;
            high = *self.rss.iter().max().unwrap();
        }
        // Available memory already excludes RSS. Cover the recent high-water
        // gap, its safety margin and up to one second of additional growth.
        let mut extra = (high - mib + high.div_ceil(4) + growth)
            .div_ceil(128)
            .max(1)
            * 128;
        let mut quarters = ((self.cpu * 4.).ceil() as usize).max(1);
        if self.intervals < 3 {
            // A quiet first full second can give some capacity back before
            // a short command exits. Keep most of the cold budget in reserve
            // and restore it immediately on growth or a broken baseline.
            if self.intervals > 0
                && elapsed >= 1.
                && self.cpu <= 0.25
                && seconds <= elapsed * 0.25
                && high <= 128
                && rise < 32
                && self.resets == 0
            {
                quarters = quarters.max(original.0.div_ceil(2).max(4).min(original.0));
                extra = extra.max(original.1 - original.1 / 3);
            } else {
                quarters = quarters.max(original.0);
                extra = extra.max(original.1);
            }
        }
        self.target = (quarters, extra);
        (self.target, Some(rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_start_gives_back_only_part_and_recovers_on_growth() {
        let mut c = Controller::default();
        let mut step = |t, cpu, mib| c.observe(t, cpu, mib, false, (20, 4096)).0;
        assert_eq!(step(0.15, 0., 40), (20, 4096));
        assert_eq!(step(1.15, 0.05, 44), (10, 2731));
        assert_eq!(step(2.15, 1., 400), (20, 4096));
    }

    #[test]
    fn fast_rise_hold_then_time_based_recovery() {
        let mut c = Controller::default();
        let mut step = |t, cpu| c.observe(t, cpu, 256, false, (8, 2048)).0;
        assert_eq!(step(1., 0.), (8, 2048));
        assert_eq!(step(2., 6.), (24, 2048));
        assert_eq!(step(3., 10.), (24, 2048));
        assert_eq!(step(5., 10.), (16, 128));
        assert_eq!(step(9., 10.), (4, 128));
        assert_eq!(c.sustained, 4.);
    }

    #[test]
    fn one_gap_is_bounded_and_repeated_loss_restores_protection() {
        let mut c = Controller::default();
        for t in 1..=4 {
            c.observe(t as f64, 0., 256, false, (32, 4096));
        }
        assert_eq!(c.observe(5., 0., 0, true, (32, 4096)), ((2, 256), None));
        assert_eq!(c.observe(6., 1., 256, false, (32, 4096)), ((2, 256), None));
        assert_eq!(c.observe(7., 1., 256, false, (32, 4096)).0, (1, 128));
        for t in 8..=12 {
            let (claim, rate) = c.observe(t as f64, 0., 0, true, (32, 4096));
            assert_eq!(rate, None);
            assert_eq!(claim, if t == 8 { (2, 256) } else { (32, 4096) });
        }
    }
}
