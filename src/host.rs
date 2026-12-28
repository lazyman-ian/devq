//! Host observations shared by admission, feedback, status and fixtures.
use crate::platform::sensors;
pub use crate::platform::{Reading, ScanIssue, Ticks};
pub use sensors::{cpu_ticks, ProcessTree};
use serde_json::{json, Value};

#[cfg(feature = "fixtures")]
fn fixture() -> Option<Value> {
    let path = std::env::var_os("DEVQ_FIXTURE_HOST")?;
    Some(
        serde_json::from_slice(&std::fs::read(path).expect("read test sensor"))
            .expect("parse test sensor"),
    )
}

pub fn capacity() -> (usize, u64) {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        if let (Some(cpu), Some(ram)) = (v["cores"].as_u64(), v["ram_mib"].as_u64()) {
            return (cpu as usize, ram);
        }
    }
    sensors::capacity()
}

pub fn cpu_percent(before: Option<Ticks>, after: Option<Ticks>) -> Option<f64> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return v["cpu_pct"].as_f64();
    }
    let (a, b) = (before?, after?);
    let diff: [u64; 4] = std::array::from_fn(|i| b[i].wrapping_sub(a[i]) as u64);
    let total = diff.iter().sum::<u64>();
    // Round the computed percentage directly to one decimal as CPython does.
    (total > 0).then(|| {
        format!("{:.1}", 100.0 * (1.0 - diff[2] as f64 / total as f64))
            .parse()
            .unwrap()
    })
}

pub fn memory_level() -> Option<&'static str> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return match v["memory"].as_str() {
            Some("normal") => Some("normal"),
            Some("warning") => Some("warning"),
            Some("critical") => Some("critical"),
            _ => None,
        };
    }

    sensors::memory_level()
}

pub fn vm_snapshot() -> Option<(u64, u64)> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return v["available_mib"].as_u64().zip(v["swapouts"].as_u64());
    }

    sensors::vm_snapshot()
}

pub fn thermal_level() -> Option<&'static str> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return match v["thermal"].as_str() {
            Some("nominal") => Some("nominal"),
            Some("fair") => Some("fair"),
            Some("serious") => Some("serious"),
            Some("critical") => Some("critical"),
            _ => None,
        };
    }

    sensors::thermal_level()
}

pub fn sample(
    before: Option<Ticks>,
    retry: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(Option<Ticks>, Value)> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return Ok((
            cpu_ticks(),
            json!({"cpu_pct":v["cpu_pct"],"memory":v["memory"],"thermal":v["thermal"]}),
        ));
    }

    let first = before.or_else(cpu_ticks);
    if before.is_none() && first.is_some() {
        retry()?;
    }
    let mut end = cpu_ticks();
    for _ in 0..4 {
        if first.is_none() || first != end || crate::check_cancel().is_err() {
            break;
        }
        retry()?;
        end = cpu_ticks();
    }
    Ok((
        end,
        json!({"cpu_pct":cpu_percent(first,end),"memory":memory_level(),"thermal":thermal_level()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrap_and_missing_sample() {
        assert_eq!(
            cpu_percent(Some([0; 4]), Some([1099, 0, 901, 0])),
            Some(54.9)
        );
        assert_eq!(
            cpu_percent(Some([u32::MAX - 2, 0, 0, 0]), Some([2, 0, 15, 0])),
            Some(25.0)
        );
        assert_eq!(cpu_percent(None, Some([0; 4])), None);
        assert_eq!(cpu_percent(Some([1; 4]), Some([1; 4])), None);
    }
    #[test]
    fn host_counters() {
        let (cores, ram) = capacity();
        assert!(cores > 0 && ram > 0);
        assert!(vm_snapshot().is_some_and(|s| s.0 > 0));
        assert!(cpu_ticks().is_some());
        assert!(thermal_level().is_some());
    }
}
