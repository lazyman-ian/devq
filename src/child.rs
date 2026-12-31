//! Preserve the caller's terminal and exit status. Single foreground job per invocation.
pub(crate) mod sampling;
use crate::platform::{child_usage, ChildUsage};
use crate::scheduler::Admission;
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, Read, Seek, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicI32, Ordering::SeqCst},
    time::Duration,
};
use wait_timeout::ChildExt;

// All Rust unit tests share a descriptor table. While spawning, a child can
// briefly hold other tests' flock descriptors until close-on-exec runs. Spawn
// tests take the write side, immediate lock-release checks take the read side.
#[cfg(test)]
pub static TEST_PROCESS_FDS: std::sync::RwLock<()> = std::sync::RwLock::new(());

static SIGNAL: AtomicI32 = AtomicI32::new(0);
static PID: AtomicI32 = AtomicI32::new(0);
extern "C" fn forward(sig: i32) {
    SIGNAL.store(sig, SeqCst);
    let pid = PID.load(SeqCst);
    if pid > 0 {
        unsafe {
            libc::kill(pid, sig);
        }
    }
}
pub fn received() -> Option<i32> {
    let sig = SIGNAL.load(SeqCst);
    (sig != 0).then_some(sig)
}
pub fn install_handlers() -> Result<()> {
    let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = forward as *const () as usize;
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        if unsafe { libc::sigaction(sig, &sa, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn capture(argv: &[String], timeout_secs: u64, input: Option<&[u8]>) -> Result<Vec<u8>> {
    // Anonymous files keep the timeout independent of pipe capacity.
    let mut out = tempfile::tempfile()?;
    let stdin = if let Some(data) = input {
        let mut file = tempfile::tempfile()?;
        file.write_all(data)?;
        file.rewind()?;
        Stdio::from(file)
    } else {
        Stdio::null()
    };
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(stdin)
        .stdout(out.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    match child.wait_timeout(Duration::from_secs(timeout_secs)) {
        Ok(Some(code)) if !code.success() => anyhow::bail!("probe returned {code}"),
        Ok(Some(_)) => (),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("probe did not finish")
        }
    }
    out.rewind()?;
    let mut result = vec![];
    out.read_to_end(&mut result)?;
    Ok(result)
}

pub(crate) fn command(args: &[String], env: &HashMap<String, String>) -> Command {
    // Inherit non-Unicode entries too. prepare only adds or overrides named keys.
    let mut c = Command::new(crate::argv::encode(&args[0]));
    c.args(args[1..].iter().map(|s| crate::argv::encode(s)))
        .envs(env);
    c
}
// Match Darwin execvp's _PATH_DEFPATH only when PATH is absent.
pub(crate) fn search_path() -> std::ffi::OsString {
    std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())
}

// Only conclude ENOENT when every candidate is absent. Permission
// failures and unusual files belong to exec itself.
pub fn preflight(name: &str) -> Option<i32> {
    let program = crate::argv::encode(name);
    let absent = |path: &std::path::Path| {
        std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let missing = if name.contains('/') {
        absent(std::path::Path::new(&program))
    } else {
        std::env::split_paths(&search_path()).all(|dir| absent(&dir.join(&program)))
    };
    missing.then(|| spawn_error(io::Error::from_raw_os_error(libc::ENOENT)))
}

pub(crate) fn spawn_error(error: io::Error) -> i32 {
    eprintln!("devq: {error}");
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}
pub fn exec(args: &[String], env: &HashMap<String, String>) -> i32 {
    // Failed direct or nested exec retains the legacy CLI error code.
    let err = command(args, env).exec();
    eprintln!("devq: {err}");
    64
}

fn measured_wait(
    child: &mut Child,
    start: f64,
    before: Option<ChildUsage>,
    admission: &mut Admission,
    details: &mut Value,
) -> io::Result<ExitStatus> {
    let mut samples = sampling::Samples::new(before.is_some());
    let mut tree = crate::host::ProcessTree::default();
    let status = loop {
        match child.wait_timeout(Duration::from_millis(samples.delay_ms())) {
            Ok(Some(code)) => break code,
            Ok(None) => {
                let usage = tree.sample(child.id() as i32);
                let target = samples.read(crate::monotonic() - start, usage, admission.original());
                let target = admission.protect_phase(crate::monotonic() - start, target);
                let old = admission.current();
                if let Err(e) = admission.update(target) {
                    eprintln!("devq: cannot update reservation: {e}");
                    samples.partial = true;
                    break child.wait()?;
                }
                samples.account(crate::monotonic() - start, old, admission.current(), target);
            }
            Err(_) => {
                samples.partial = true;
                break child.wait()?;
            }
        }
    };
    admission.cache_exit();
    let Some(before) = before else {
        return Ok(status);
    };
    let elapsed = (crate::monotonic() - start).max(0.001);
    let after = child_usage();
    let seconds = (after.seconds - before.seconds).max(0.);
    samples.peak = samples.peak.max(after.peak_mib);
    details["peak_mib"] = json!(samples.peak);
    let held = admission.current();
    samples.account(elapsed, held, held, held);
    samples.finish(details, seconds, elapsed);
    if tree.retries > 0 {
        details["scan_stats"]["retries"] = serde_json::json!(tree.retries)
    }
    Ok(status)
}

pub fn run(
    args: &[String],
    env: &HashMap<String, String>,
    admission: &mut Admission,
    measured: bool,
    started: &mut Option<f64>,
    details: &mut Value,
) -> Result<i32> {
    let start = crate::monotonic();
    let before = measured.then(child_usage);
    crate::check_cancel()?;
    let mut child = match command(args, env).spawn() {
        Ok(p) => p,
        Err(e) => return Ok(spawn_error(e)),
    };
    track(child.id());
    // Include spawn overhead only for commands that actually launched.
    *started = Some(start);
    let status = measured_wait(&mut child, start, before, admission, details);
    untrack();
    let status = status?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

pub(crate) fn track(pid: u32) {
    PID.store(pid as i32, SeqCst);
    // Cover the interval between the last cancellation check and publishing the pid.
    if let Some(sig) = received() {
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
}

pub(crate) fn untrack() {
    PID.store(0, SeqCst);
}
