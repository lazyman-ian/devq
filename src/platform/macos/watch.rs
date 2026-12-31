//! Watch for changes to the existing lock files without taking their locks.
use std::{
    fs::File,
    io, mem,
    os::fd::{AsRawFd, FromRawFd},
    ptr,
    time::Duration,
};

pub struct Watch {
    queue: File,
    _files: Vec<File>,
}

impl Watch {
    pub fn register(files: impl Iterator<Item = io::Result<File>>) -> io::Result<Self> {
        Self::vnode(files, libc::NOTE_ATTRIB)
    }

    pub fn unlock(file: &File) -> io::Result<Self> {
        // Watch the exact file used for flock, even if its path changes.
        Self::vnode(std::iter::once(file.try_clone()), libc::NOTE_FUNLOCK)
    }

    fn vnode(files: impl Iterator<Item = io::Result<File>>, notes: u32) -> io::Result<Self> {
        // SAFETY: kqueue takes no arguments and returns a fresh descriptor.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let files = files.collect::<io::Result<Vec<_>>>()?;
        let events: Vec<libc::kevent> = files
            .iter()
            .map(|f| libc::kevent {
                ident: f.as_raw_fd() as _,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: notes,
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

    // The queue file signals normal releases. Process exits also cover a
    // writer dying before it publishes its release. Recheck identities after
    // a wake, since a PID alone is never sufficient proof of ownership.
    pub fn watch_exits(&self, pids: impl Iterator<Item = u32>) -> io::Result<()> {
        let mut changes: Vec<_> = pids
            .map(|pid| libc::kevent {
                ident: pid as _,
                filter: libc::EVFILT_PROC,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: libc::NOTE_EXIT,
                data: 0,
                udata: ptr::null_mut(),
            })
            .collect();
        // A signal delivered between the cancellation check and kevent
        // must also wake a waiter with no imminent sampling deadline.
        changes.extend(
            [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT].map(|sig| libc::kevent {
                ident: sig as _,
                filter: libc::EVFILT_SIGNAL,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: ptr::null_mut(),
            }),
        );
        // SAFETY: kevent consumes the live slice and writes no output.
        if unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                changes.as_ptr(),
                changes.len() as _,
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        } < 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn wait(&self, duration: Duration) -> io::Result<bool> {
        self.wait_for(Some(duration))
    }

    pub fn wait_for(&self, duration: Option<Duration>) -> io::Result<bool> {
        let timeout = duration.map(|duration| libc::timespec {
            tv_sec: duration.as_secs() as _,
            tv_nsec: duration.subsec_nanos() as _,
        });
        let mut event = mem::MaybeUninit::<libc::kevent>::uninit();
        // SAFETY: kevent writes at most one event. We need only the count.
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                timeout.as_ref().map_or(ptr::null(), ptr::from_ref),
            )
        };
        if count < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count > 0)
        }
    }
}
