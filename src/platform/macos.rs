//! Darwin process accounting and queue identity.
pub mod sensors;
mod watch;
pub use watch::Watch;

use super::ChildUsage;
use anyhow::{ensure, Result};
use std::{os::unix::ffi::OsStringExt, path::PathBuf};

pub fn online_cpus() -> usize {
    // SAFETY: sysconf reads a fixed numeric property without pointers.
    unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize
}

pub fn monotonic() -> f64 {
    // Keep on-disk timestamps comparable with earlier mach_absolute_time samples.
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    assert_eq!(rc, 0);
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

// Resolve the same directory across terminals and sandboxed clients, regardless
// of HOME, the working directory and process-specific TMPDIR.
pub fn queue_dir() -> Result<PathBuf> {
    if cfg!(all(
        feature = "isolated-cli",
        not(feature = "fixtures"),
        not(test)
    )) {
        return Ok(crate::home());
    }
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: confstr writes at most buf.len() bytes including the trailing NUL.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    directory_from_confstr(buf, n)
}

fn directory_from_confstr(mut buf: Vec<u8>, n: usize) -> Result<PathBuf> {
    if n > 1 && n <= buf.len() {
        buf.truncate(n - 1)
    } else {
        buf = crate::capture(
            &["/usr/bin/getconf".into(), "DARWIN_USER_TEMP_DIR".into()],
            3,
            None,
        )?;
        while buf.last() == Some(&b'\n') {
            buf.pop();
        }
    }
    let root = PathBuf::from(std::ffi::OsString::from_vec(buf));
    ensure!(
        root.is_absolute(),
        "cannot resolve the canonical per-user temporary directory"
    );
    Ok(root)
}

pub fn child_usage() -> ChildUsage {
    // SAFETY: getrusage fills the local buffer for reaped children.
    let usage = unsafe {
        let mut usage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage);
        usage
    };
    normalize(&usage)
}

fn normalize(usage: &libc::rusage) -> ChildUsage {
    let user = usage.ru_utime;
    let sys = usage.ru_stime;
    ChildUsage {
        seconds: (user.tv_sec + sys.tv_sec) as f64 + (user.tv_usec + sys.tv_usec) as f64 / 1e6,
        // Darwin reports ru_maxrss in bytes.
        peak_mib: (usage.ru_maxrss.max(0) as u64).div_ceil(1 << 20),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_confstr_buffer_uses_the_same_user_directory() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.write().unwrap();
        let root = queue_dir()?;
        assert_eq!(directory_from_confstr(vec![0], 2)?, root);
        assert!(directory_from_confstr(b"relative\0".to_vec(), 9).is_err());
        Ok(())
    }

    #[test]
    fn child_cpu_and_peak_use_seconds_and_rounded_up_mib() {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        usage.ru_utime.tv_sec = 1;
        usage.ru_stime.tv_sec = 2;
        usage.ru_utime.tv_usec = 750_000;
        usage.ru_stime.tv_usec = 500_000;
        usage.ru_maxrss = (1 << 20) + 1;
        let reading = normalize(&usage);
        assert_eq!(reading.seconds, 4.25);
        assert_eq!(reading.peak_mib, 2);
        usage.ru_maxrss = -1;
        assert_eq!(normalize(&usage).peak_mib, 0);
        assert!(child_usage().seconds >= 0.);
    }
}
