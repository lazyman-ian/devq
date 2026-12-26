//! Preserve the caller's terminal and exit status. Single foreground job per invocation.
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

fn command(args: &[String], env: &HashMap<String, String>) -> Command {
    // Inherit non-Unicode entries too. prepare only adds or overrides named keys.
    let mut c = Command::new(crate::argv::encode(&args[0]));
    c.args(args[1..].iter().map(|s| crate::argv::encode(s)))
        .envs(env);
    c
}
fn spawn_error(error: io::Error) -> i32 {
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

fn usage() -> libc::rusage {
    unsafe {
        let mut usage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage);
        usage
    }
}
fn cpu(usage: &libc::rusage) -> f64 {
    let user = usage.ru_utime;
    let sys = usage.ru_stime;
    (user.tv_sec + sys.tv_sec) as f64 + (user.tv_usec + sys.tv_usec) as f64 / 1e6
}
fn measured_wait(
    child: &mut Child,
    start: f64,
    before: libc::rusage,
    details: &mut Value,
) -> io::Result<ExitStatus> {
    let (mut samples, mut peak, mut partial) = (0u64, 0u64, false);
    let status = loop {
        let ms = match samples {
            0 => 150,
            1..=4 => 600,
            _ => 1500,
        };
        match child.wait_timeout(Duration::from_millis(ms)) {
            Ok(Some(code)) => break code,
            Ok(None) => {
                let (size, missing) = crate::host::tree_rss(child.id() as i32);
                partial |= missing;
                peak = peak.max(size);
                samples += 1;
            }
            Err(_) => {
                partial = true;
                break child.wait()?;
            }
        }
    };
    let elapsed = (crate::monotonic() - start).max(0.001);
    let after = usage();
    let seconds = (cpu(&after) - cpu(&before)).max(0.);
    let peak = peak.max(after.ru_maxrss.max(0) as u64);
    details["cpu_seconds"] = json!((seconds * 1e4).round_ties_even() / 1e4);
    details["cpu_cores"] = json!((seconds / elapsed * 1e3).round_ties_even() / 1e3);
    details["peak_mib"] = json!(peak.div_ceil(1 << 20));
    details["tree_samples"] = json!(samples);
    details["partial_tree"] = json!(partial);
    Ok(status)
}

pub fn run(
    args: &[String],
    env: &HashMap<String, String>,
    measured: bool,
    started: f64,
    details: &mut Value,
) -> Result<i32> {
    let before = measured.then(usage);
    crate::check_cancel()?;
    let mut child = match command(args, env).spawn() {
        Ok(p) => p,
        Err(e) => return Ok(spawn_error(e)),
    };
    PID.store(child.id() as i32, SeqCst);
    // Cover the interval between the last cancellation check and publishing the pid.
    if let Some(sig) = received() {
        unsafe {
            libc::kill(child.id() as i32, sig);
        }
    }
    let status = if let Some(usage) = before {
        measured_wait(&mut child, started, usage, details)
    } else {
        child.wait()
    };
    PID.store(0, SeqCst);
    let status = status?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}
