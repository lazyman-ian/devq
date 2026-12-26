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

pub fn slot_paths(base: &Path, lane: &str, count: usize) -> Vec<PathBuf> {
    (1..=count).map(|n| slot_path(base, lane, n)).collect()
}

fn slot_path(base: &Path, lane: &str, n: usize) -> PathBuf {
    // The original heavy lock is shared with lockf -k and older runners.
    if lane == "heavy" && n == 1 {
        base.to_owned()
    } else {
        base.with_file_name(format!("dev-limit-{lane}-{n}.lock"))
    }
}

pub fn notify_release(base: &Path, lane: &str, slot: usize) {
    if let Ok(path) = CString::new(slot_path(base, lane, slot).as_os_str().as_bytes()) {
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

fn acquire(file: &File, mode: libc::c_int, blocking: bool) -> Result<bool> {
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

pub(super) fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = open_lock(path, false).context("open worker slot")?;
    Ok(flock(&file, false)?.then_some(file))
}

fn resource(base: &Path, name: &str, mode: libc::c_int) -> Result<File> {
    let file = open_lock(&base.with_file_name(name), false).context("open resource lock")?;
    if !acquire(&file, mode, false)? {
        let scope = commands::lock_scope(name);
        eprintln!("devq: waiting for {scope} lock, no worker slot held");
        acquire(&file, mode, true)?;
    }
    Ok(file)
}

// Acquire a group first so same-group waiters never occupy the machine
// gate. A previous runner or --heavy still takes that gate exclusively.
pub(super) fn lock_resource(base: &Path, name: &str, held: &mut Vec<File>) -> Result<()> {
    let group = resource(base, name, libc::LOCK_EX);
    if commands::mobile::scope(name).is_none() {
        held.push(group?);
        return Ok(());
    }
    let mode = match group {
        Ok(file) => {
            held.push(file);
            libc::LOCK_SH
        }
        Err(err)
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied) =>
        {
            // A sandbox may only allow the legacy files. Preserve exclusion.
            eprintln!("devq: mobile lock access denied, using exclusive machine lock");
            libc::LOCK_EX
        }
        Err(err) => return Err(err),
    };
    held.push(resource(base, commands::MACHINE, mode)?);
    Ok(())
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

    // The reservation budget spans both lanes. An unavailable secondary
    // watch must never disable notifications from our own lane.
    pub(super) fn cross_lane(primary: &[PathBuf], secondary: Vec<PathBuf>) -> Self {
        let mut all = primary.to_vec();
        all.extend(secondary);
        Self(
            Watch::register(&all)
                .or_else(|_| Watch::register(primary))
                .ok(),
        )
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
    fn wake_is_only_a_hint_and_lock_ownership_survives_watcher_close() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("legacy.lock");
        let paths = slot_paths(&base, "heavy", 3);
        assert_eq!(paths[0], base);
        assert_eq!(paths[2], dir.path().join("dev-limit-heavy-3.lock"));
        let held = try_lock(&base)?.unwrap();
        let mut observer = ReleaseEvents::new(&paths);
        notify_release(&base, "heavy", 1);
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
        let base = dir.path().join("legacy.lock");
        let machine = dir.path().join(commands::MACHINE);
        File::create(&machine)?;
        let group = commands::mobile::SCOPES[0].1;
        File::create(dir.path().join(group))?
            .set_permissions(std::fs::Permissions::from_mode(0o000))?;
        if unsafe { libc::geteuid() } == 0 {
            return Ok(()); // root ignores file mode bits
        }
        let mut held = Vec::new();
        lock_resource(&base, group, &mut held)?;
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
