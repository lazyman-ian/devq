use crate::{check_cancel, commands, platform::Watch};
use anyhow::{Context, Result};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};

pub fn slot_paths(base: &Path, count: usize) -> Vec<PathBuf> {
    (1..=count).map(|n| slot_path(base, n)).collect()
}

fn slot_path(base: &Path, n: usize) -> PathBuf {
    base.with_file_name(format!("dev-limit-pool-{n}.lock"))
}

pub fn notify_release(base: &Path, slot: usize) {
    if let Ok(path) = CString::new(slot_path(base, slot).as_os_str().as_bytes()) {
        // SAFETY: the path is NUL terminated and NULL means "use the current time".
        unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                path.as_ptr(),
                ptr::null(),
                libc::AT_SYMLINK_NOFOLLOW,
            );
        }
    }
}

// O_CREAT | O_RDONLY is required for legacy read-only locks. OpenOptions
// disallows that combination. CLOEXEC prevents children from keeping a slot.
pub(super) fn open_lock(path: &Path, writable: bool) -> io::Result<File> {
    let cpath = CString::new(path.as_os_str().as_bytes())?;
    let flags = libc::O_CREAT
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if writable {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
    // SAFETY: open accepts this NUL terminated path and the promoted mode argument.
    let fd = unsafe { libc::open(cpath.as_ptr(), flags, 0o600 as libc::c_int) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: open returned a new descriptor. File is its sole owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub(super) fn read_existing(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

pub(super) fn admission_gate(base: &Path) -> io::Result<File> {
    let path = base.with_file_name("dev-limit-admission.lock");
    match open_lock(&path, true) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => read_existing(&path),
        other => other,
    }
}

// Every caller keeps the File alive for the entire protected operation.
// Never delete a lock path. Closing the final descriptor releases the lock.
pub(super) fn flock(file: &File, blocking: bool) -> Result<bool> {
    acquire(file, libc::LOCK_EX, blocking)
}

pub(super) fn acquire(file: &File, mode: libc::c_int, blocking: bool) -> Result<bool> {
    let op = if blocking { mode } else { mode | libc::LOCK_NB };
    loop {
        check_cancel()?;
        // SAFETY: file owns a live descriptor. The signal handler does not close it.
        if unsafe { libc::flock(file.as_raw_fd(), op) } == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::WouldBlock if !blocking => return Ok(false),
            io::ErrorKind::Interrupted => continue,
            _ => return Err(err.into()),
        }
    }
}

// Keep blocking flock for the default path. macOS flock has no timed mode.
// A timed waiter retries the very same lock without holding any worker slot.
pub(super) fn wait_lock(file: &File, mode: i32, wait: super::Wait) -> Result<()> {
    wait_with_retry(file, mode, wait, None)
}

// Long resource conflicts outlast admission transactions. Keep quick retries
// for short jobs and near the deadline. No slot or other resource is held.
fn retry_delay(resource_elapsed: Option<f64>, remaining: f64) -> f64 {
    const SLOW_RETRY: f64 = 0.06;
    const DEADLINE_WINDOW: f64 = 0.1;
    let step = if resource_elapsed.is_some_and(|s| s >= 0.5)
        && remaining >= SLOW_RETRY + DEADLINE_WINDOW
    {
        SLOW_RETRY
    } else {
        0.02
    };
    step.min(remaining)
}

fn wait_with_retry(
    file: &File,
    mode: i32,
    wait: super::Wait,
    resource: Option<(&str, f64)>,
) -> Result<()> {
    wait.check()?;
    if let Some(deadline) = wait.deadline {
        // Arm before rechecking, so an unlock during setup cannot be missed.
        // One shared holder can leave while others still own the machine.
        let mut events = ReleaseEvents(match resource {
            Some((commands::MACHINE, _)) => Watch::unlock(file).ok(),
            _ => None,
        });
        // Even a status probe can drop a shared lock. Bound the extra
        // retries per conflict while allowing a burst of eight jobs to drain.
        let mut hints_left = 8;
        while !acquire(file, mode, false)? {
            let now = super::monotonic();
            let elapsed = resource.map(|(_, start)| now - start);
            let delay = retry_delay(elapsed, (deadline - now).max(0.));
            if events.wait(delay, delay)? {
                hints_left -= 1;
                if hints_left == 0 {
                    events = ReleaseEvents(None);
                }
            }
            wait.check()?;
        }
    } else {
        acquire(file, mode, true)?;
    }
    wait.check()
}

#[cfg(test)]
pub(crate) fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = open_lock(path, false).context("open worker slot")?;
    Ok(flock(&file, false)?.then_some(file))
}

// Never sleep on the second member of a bundle while owning the first.
// A contended member is awaited alone, then every other member is tried
// nonblocking. This works with older clients using the same flock files.
struct Resource<'a> {
    name: &'a str,
    mode: i32,
}
pub(super) struct Held {
    // Record the end immediately before the descriptor releases its flock.
    _interval: super::contention::Interval,
    _file: File,
}

pub struct Resources<'a> {
    pub(super) names: &'a [String],
    pub recorder: super::contention::Recorder,
    base: &'a Path,
    locks: Vec<Resource<'a>>,
}

// An admission hint only. Preserve a runnable waiter's place across
// unlock/retry without putting filenames or command arguments in the gate.
#[derive(Default, Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Scopes(u64, u8, i32);
impl Scopes {
    pub fn conflicts(self, other: Self) -> bool {
        (self.0 != 0 && self.0 == other.0)
            || (self.1 != 0 && self.1 == other.1)
            || (self.2 != 0
                && other.2 != 0
                && (self.2 == libc::LOCK_EX || other.2 == libc::LOCK_EX))
    }
}
impl<'a> Resources<'a> {
    pub(super) fn scopes(&self) -> Scopes {
        let mut scopes = Scopes::default();
        for item in &self.locks {
            if item.name == commands::MACHINE {
                scopes.2 = item.mode
            } else if let Some(index) = commands::mobile::SCOPES
                .iter()
                .position(|(_, f)| *f == item.name)
            {
                scopes.1 = (index + 1) as u8;
            } else if let Some(digest) = item
                .name
                .strip_prefix("dev-limit-worktree-")
                .and_then(|s| s.strip_suffix(".lock"))
            {
                scopes.0 = u64::from_str_radix(digest, 16).unwrap_or(0);
            }
        }
        scopes
    }

    pub fn new(base: &'a Path, names: &'a [String]) -> Self {
        let mut locks = Vec::new();
        for name in names {
            let browser = name == commands::BROWSER;
            if !browser {
                locks.push(Resource {
                    name,
                    mode: libc::LOCK_EX,
                })
            }
            if browser || commands::mobile::scope(name).is_some() {
                locks.push(Resource {
                    name: commands::MACHINE,
                    mode: libc::LOCK_SH,
                });
            }
        }
        Self {
            base,
            locks,
            names,
            recorder: Default::default(),
        }
    }

    pub(super) fn take(
        &mut self,
        details: &mut serde_json::Value,
        registration: &mut super::waiters::Registration,
        wait: super::Wait,
    ) -> Result<Vec<Held>> {
        let mut held = Vec::with_capacity(self.locks.len());
        let mut first = None;
        'retry: loop {
            wait.check()?;
            for (index, item) in self.locks.iter().enumerate() {
                if Some(index) == first {
                    continue;
                }
                let file = match open_lock(&self.base.with_file_name(item.name), false) {
                    Ok(file) => file,
                    Err(e)
                        if e.kind() == io::ErrorKind::PermissionDenied
                            && commands::mobile::scope(item.name).is_some() =>
                    {
                        eprintln!("devq: mobile lock access denied, using exclusive machine lock");
                        held.clear();
                        self.locks.remove(index);
                        self.locks[index].mode = libc::LOCK_EX;
                        details["machine_lock_rule"] =
                            serde_json::json!(commands::MachineRule::MobileFallback);
                        first = None;
                        continue 'retry;
                    }
                    Err(e) => return Err(e).context("open resource lock"),
                };
                let trace = |waiting| {
                    self.recorder
                        .start(self.base, item.name, item.mode == libc::LOCK_SH, waiting)
                };
                let hold = |file| Held {
                    _interval: trace(false),
                    _file: file,
                };
                if !acquire(&file, item.mode, false)? {
                    held.clear();
                    registration.withdraw();
                    let scope = commands::lock_scope(item.name);
                    eprintln!(
                        "{} for {scope} lock, waited={}ms, no worker slot held",
                        crate::output::waiting(),
                        wait.elapsed_ms()
                    );
                    let start = super::monotonic();
                    let interval = trace(true);
                    let result = wait_with_retry(&file, item.mode, wait, Some((item.name, start)));
                    drop(interval);
                    let dt = ((super::monotonic() - start) * 1000.).round() as u64;
                    let total = details["exclusive_ms"].as_u64().unwrap_or_default();
                    details["exclusive_ms"] = serde_json::json!(total.saturating_add(dt));
                    let entry = &mut details["lock_wait_ms"][scope];
                    *entry =
                        serde_json::json!(entry.as_u64().unwrap_or_default().saturating_add(dt));
                    result?;
                    held.push(hold(file));
                    first = Some(index);
                    continue 'retry;
                }
                held.push(hold(file));
            }
            held.reverse();
            return Ok(held);
        }
    }
}

// Notifications are hints. Arm before trying the locks, then retry all of
// them on wake or timeout, including when using a runner that never notifies.
pub(super) struct ReleaseEvents(Option<Watch>);

impl ReleaseEvents {
    pub(super) fn new(paths: &[PathBuf]) -> Self {
        Self(Watch::register(paths.iter().map(|p| open_lock(p, false))).ok())
    }

    pub(super) fn wait(&mut self, timeout: f64, fallback: f64) -> Result<bool> {
        check_cancel()?;
        if let Some(watch) = &self.0 {
            match watch.wait(Duration::from_secs_f64(timeout)) {
                Ok(triggered) => {
                    check_cancel()?;
                    return Ok(triggered);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    check_cancel()?;
                    return Ok(false);
                }
                Err(_) => self.0 = None,
            }
        }
        pause(fallback)?;
        Ok(false)
    }
}

pub(crate) fn pause(seconds: f64) -> Result<()> {
    check_cancel()?;
    let millis = (seconds * 1000.0).ceil() as i32;
    // SAFETY: zero descriptors and a NULL array implement an interruptible sleep.
    if unsafe { libc::poll(ptr::null_mut(), 0, millis) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err.into());
        }
    }
    check_cancel()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_resource_retries_preserve_both_deadline_edges() {
        assert_eq!(retry_delay(None, 1.0), 0.02);
        assert_eq!(retry_delay(Some(0.499), 1.0), 0.02);
        assert_eq!(retry_delay(Some(0.5), 1.0), 0.06);
        assert_eq!(retry_delay(Some(1.0), 0.159), 0.02);
        assert_eq!(retry_delay(Some(1.0), 0.009), 0.009);
    }

    #[test]
    fn record_wait_then_hold_for_a_shared_request() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let machine = base.with_file_name(commands::MACHINE);
        let owner = try_lock(&machine)?.unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(owner);
        });
        let names = [commands::BROWSER.to_owned()];
        let mut request = Resources::new(&base, &names);
        let mut details = serde_json::json!({});
        let held = request.take(
            &mut details,
            &mut super::super::waiters::Registration {
                base: &base,
                waiting: false,
            },
            super::super::Wait::new(super::super::monotonic(), Some(2000)),
        )?;
        release.join().unwrap();
        assert!(try_lock(&machine)?.is_none());
        drop(held);
        request.recorder.finish(&mut details);
        let spans = details["lock_trace"]["spans"].as_array().unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["waiting"], true);
        assert_eq!(spans[1]["waiting"], false);
        assert_eq!(spans[0]["key"], spans[1]["key"]);
        assert!(spans
            .iter()
            .all(|s| s["scope"] == "machine" && s["shared"] == true));
        Ok(())
    }

    #[test]
    fn priorities_distinguish_shared_machine_and_project_owners() {
        let scopes = |name: &str| Resources::new(Path::new("/tmp/q"), &[name.to_owned()]).scopes();
        let a = scopes(commands::mobile::SCOPES[0].1);
        assert!(a.conflicts(a));
        assert!(!a.conflicts(scopes(commands::mobile::SCOPES[1].1)));
        assert!(a.conflicts(scopes(commands::MACHINE)));
        assert!(!a.conflicts(scopes(commands::BROWSER)));
        let project = scopes("dev-limit-worktree-000000000000aaaa.lock");
        assert!(project.conflicts(project));
        assert!(!project.conflicts(scopes("dev-limit-worktree-000000000000aaab.lock")));
    }

    #[test]
    fn machine_unlock_wakes_on_each_reader_but_only_flock_grants_access() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(commands::MACHINE);
        let reader = open_lock(&path, false)?;
        let other = read_existing(&path)?;
        let writer = read_existing(&path)?;
        assert!(acquire(&reader, libc::LOCK_SH, false)?);
        assert!(acquire(&other, libc::LOCK_SH, false)?);
        let events = Watch::unlock(&writer)?;
        assert!(!flock(&writer, false)?);
        drop(reader);
        assert!(events.wait(Duration::from_secs(1))?);
        assert!(!flock(&writer, false)?);
        drop(other);
        assert!(events.wait(Duration::from_secs(1))?);
        assert!(flock(&writer, false)?);
        drop(events);
        assert!(try_lock(&path)?.is_none());
        drop(writer);
        assert!(try_lock(&path)?.is_some());
        Ok(())
    }

    #[test]
    fn wake_is_only_a_hint_and_lock_ownership_survives_watcher_close() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("dev-limit-pool-1.lock");
        let paths = slot_paths(&base, 3);
        assert_eq!(paths[0], base);
        assert_eq!(paths[2], dir.path().join("dev-limit-pool-3.lock"));
        let held = try_lock(&base)?.unwrap();
        let mut observer = ReleaseEvents::new(&paths);
        notify_release(&base, 1);
        assert!(observer.wait(0.2, 0.0)?);
        drop(observer);
        assert!(try_lock(&base)?.is_none());
        drop(held);
        assert!(try_lock(&base)?.is_some());
        Ok(())
    }

    #[test]
    fn watcher_setup_failure_keeps_polling_available() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut events = ReleaseEvents::new(&[dir.path().join("missing/slot")]);
        assert!(!events.wait(0., 0.)?);
        Ok(())
    }

    #[test]
    fn mobile_lock_denied_keeps_exclusive_machine_protection() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("dev-limit-pool-1.lock");
        let machine = dir.path().join(commands::MACHINE);
        File::create(&machine)?;
        let group = commands::mobile::SCOPES[0].1;
        File::create(dir.path().join(group))?
            .set_permissions(std::fs::Permissions::from_mode(0o000))?;
        if unsafe { libc::geteuid() } == 0 {
            return Ok(()); // root ignores file mode bits
        }
        let names = [group.to_owned()];
        let mut details = serde_json::json!({});
        let held = Resources::new(&base, &names).take(
            &mut details,
            &mut super::super::waiters::Registration {
                base: &base,
                waiting: false,
            },
            super::super::Wait::new(super::super::monotonic(), None),
        )?;
        let reader = read_existing(&machine)?;
        assert_eq!(details["machine_lock_rule"], "mobile-fallback");
        assert!(!acquire(&reader, libc::LOCK_SH, false)?);
        drop(held);
        assert!(acquire(&reader, libc::LOCK_SH, false)?);
        Ok(())
    }

    #[test]
    fn reject_symlink_without_replacing_target() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lock");
        let target = dir.path().join("file");
        std::fs::write(&target, b"unchanged")?;
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(open_lock(&path, true).is_err());
        assert_eq!(std::fs::read(target)?, b"unchanged");
        Ok(())
    }
}
