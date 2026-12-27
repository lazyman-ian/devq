use crate::{check_cancel, commands};
use anyhow::{Context, Result};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io, mem,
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
    wait.check()?;
    if wait.deadline.is_none() {
        acquire(file, mode, true)?;
    } else {
        while !acquire(file, mode, false)? {
            pause(wait.bound(0.02))?;
            wait.check()?;
        }
    }
    wait.check()
}

#[cfg(test)]
pub(super) fn try_lock(path: &Path) -> Result<Option<File>> {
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
pub(super) struct Resources<'a> {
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
    pub fn scopes(&self) -> Scopes {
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
        Self { base, locks }
    }

    pub fn take(
        &mut self,
        details: &mut serde_json::Value,
        registration: &mut super::waiters::Registration,
        wait: super::Wait,
    ) -> Result<Vec<File>> {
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
                        first = None;
                        continue 'retry;
                    }
                    Err(e) => return Err(e).context("open resource lock"),
                };
                if !acquire(&file, item.mode, false)? {
                    held.clear();
                    registration.withdraw();
                    let scope = commands::lock_scope(item.name);
                    eprintln!(
                        "devq: waiting for {scope} lock, waited={}ms, no worker slot held",
                        wait.elapsed_ms()
                    );
                    let start = super::monotonic();
                    let result = wait_lock(&file, item.mode, wait);
                    let dt = ((super::monotonic() - start) * 1000.).round() as u64;
                    let total = details["exclusive_ms"].as_u64().unwrap_or_default();
                    details["exclusive_ms"] = serde_json::json!(total.saturating_add(dt));
                    let entry = &mut details["lock_wait_ms"][scope];
                    *entry =
                        serde_json::json!(entry.as_u64().unwrap_or_default().saturating_add(dt));
                    result?;
                    held.push(file);
                    first = Some(index);
                    continue 'retry;
                }
                held.push(file);
            }
            held.reverse();
            return Ok(held);
        }
    }
}

// Notifications are hints. Arm before trying the locks, then retry all of
// them on wake or timeout, including when using a runner that never notifies.
struct Watch {
    queue: File,
    _files: Vec<File>,
}

impl Watch {
    fn register(paths: &[PathBuf]) -> io::Result<Self> {
        // SAFETY: kqueue takes no arguments and returns a fresh descriptor.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let files = paths
            .iter()
            .map(|p| open_lock(p, false))
            .collect::<io::Result<Vec<_>>>()?;
        let events: Vec<libc::kevent> = files
            .iter()
            .map(|f| libc::kevent {
                ident: f.as_raw_fd() as _,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_ATTRIB,
                data: 0,
                udata: ptr::null_mut(),
            })
            .collect();
        // SAFETY: events and their monitored files live throughout registration.
        if unsafe {
            libc::kevent(
                fd,
                events.as_ptr(),
                events.len() as _,
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            queue,
            _files: files,
        })
    }

    fn wait(&self, duration: Duration) -> io::Result<bool> {
        let timeout = libc::timespec {
            tv_sec: duration.as_secs() as _,
            tv_nsec: duration.subsec_nanos() as _,
        };
        let mut event = mem::MaybeUninit::<libc::kevent>::uninit();
        // SAFETY: kevent writes at most one event. We need only the count.
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            )
        };
        if count < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count > 0)
        }
    }
}

pub(super) struct ReleaseEvents(Option<Watch>);

impl ReleaseEvents {
    pub(super) fn new(paths: &[PathBuf]) -> Self {
        Self(Watch::register(paths).ok())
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

pub(super) fn pause(seconds: f64) -> Result<()> {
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
    fn wake_is_only_a_hint_and_lock_ownership_survives_watcher_close() -> Result<()> {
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
    fn mobile_lock_denied_keeps_exclusive_machine_protection() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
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
        let held = Resources::new(&base, &names).take(
            &mut serde_json::json!({}),
            &mut super::super::waiters::Registration {
                base: &base,
                waiting: false,
            },
            super::super::Wait::new(super::super::monotonic(), None),
        )?;
        let reader = read_existing(&machine)?;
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
