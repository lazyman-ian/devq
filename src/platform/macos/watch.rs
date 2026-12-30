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

    pub fn wait(&self, duration: Duration) -> io::Result<bool> {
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
