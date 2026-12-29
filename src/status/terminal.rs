//! Terminal ownership for the live display. Pipes and snapshots never enter it.
use crate::child;
use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static SUSPEND: AtomicBool = AtomicBool::new(false);
extern "C" fn suspend(_: i32) {
    SUSPEND.store(true, Ordering::Relaxed);
}

pub(super) struct Terminal {
    saved: Option<libc::termios>,
    previous: Option<libc::sigaction>,
}

// tcgetpgrp requires the caller's controlling terminal. Both descriptors
// must refer to it, and devq must own the foreground, before reading keys.
fn enable_keys() -> Option<libc::termios> {
    unsafe {
        let group = libc::getpgrp();
        if libc::tcgetpgrp(0) != group || libc::tcgetpgrp(1) != group {
            return None;
        }
        let mut saved = std::mem::zeroed();
        if libc::tcgetattr(0, &mut saved) != 0 {
            return None;
        }
        let mut mode = saved;
        mode.c_lflag &= !(libc::ICANON | libc::ECHO);
        // Bound a read even if a signal flushes the input after poll.
        mode.c_cc[libc::VMIN] = 0;
        mode.c_cc[libc::VTIME] = 1;
        (libc::tcsetattr(0, libc::TCSANOW, &mode) == 0).then_some(saved)
    }
}

fn screen(sequence: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(sequence)?;
    out.flush()
}

impl Terminal {
    pub(super) fn background() -> bool {
        let owner = unsafe { libc::tcgetpgrp(1) };
        owner > 0 && owner != unsafe { libc::getpgrp() }
    }

    pub(super) fn enter() -> io::Result<Self> {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous = unsafe { std::mem::zeroed() };
        action.sa_sigaction = suspend as *const () as usize;
        if unsafe { libc::sigaction(libc::SIGTSTP, &action, &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let session = Self {
            saved: enable_keys(),
            previous: Some(previous),
        };
        screen(b"\x1b[?1049h\x1b[?25l")?;
        Ok(session)
    }

    pub(super) fn keys(&self) -> bool {
        self.saved.is_some()
    }

    fn leave(&mut self) {
        let Some(previous) = self.previous.take() else {
            return;
        };
        if let Some(saved) = self.saved.take() {
            while unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) } != 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
        let _ = screen(b"\x1b[0m\x1b[?25h\x1b[?1049l");
        unsafe { libc::sigaction(libc::SIGTSTP, &previous, std::ptr::null_mut()) };
    }

    pub(super) fn wait(&mut self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        while child::received().is_none() {
            if SUSPEND.swap(false, Ordering::Relaxed) {
                // Restore the shell before stopping, and repaint on fg.
                self.leave();
                unsafe { libc::raise(libc::SIGTSTP) };
                if Self::background() || child::received().is_some() {
                    return Ok(true);
                }
                *self = Self::enter()?;
                return Ok(false);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let mut input = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = remaining.as_millis().max(1) as i32;
            let ready = unsafe { libc::poll(&mut input, self.keys().into(), ms) };
            if ready == 0 {
                return Ok(false);
            }
            if ready > 0 {
                if input.revents & libc::POLLIN == 0 {
                    return Ok(true); // disconnected terminal
                }
                let mut key = 0u8;
                match unsafe { libc::read(0, (&mut key as *mut u8).cast(), 1) } {
                    0 if SUSPEND.load(Ordering::Relaxed) => continue,
                    0 => return Ok(true),
                    1 if matches!(key, b'q' | b'Q') => return Ok(true),
                    1 => continue,
                    _ => (),
                }
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        Ok(true)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.leave();
    }
}

// An isolated controlling terminal lets us check suspend/resume and Drop
// without changing the test runner's terminal or process-wide handlers.
#[test]
fn suspend_and_early_return_restore_terminal_modes() -> io::Result<()> {
    use std::{env, process::Command};
    const CHILD: &str = "DEVQ_TEST_STATUS_PTY";
    if env::var_os(CHILD).is_none() {
        let _guard = child::TEST_PROCESS_FDS.write().unwrap();
        let output = Command::new("/usr/bin/script")
            .args(["-q", "/dev/null"])
            .arg(env::current_exe()?)
            .args([
                "--exact",
                "status::terminal::suspend_and_early_return_restore_terminal_modes",
            ])
            .env(CHILD, "1")
            .output()?;
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && out.contains("1 passed"), "{out}");
        assert_eq!(out.matches("\x1b[?1049h").count(), 2);
        assert_eq!(out.matches("\x1b[?1049l").count(), 2);
        return Ok(());
    }

    let mode = || unsafe {
        let mut current = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(0, &mut current), 0);
        current.c_lflag & (libc::ICANON | libc::ECHO)
    };
    // The parent has no shell to run fg. Return immediately from the
    // re-raised signal after leave() restores the previous disposition.
    unsafe { libc::signal(libc::SIGTSTP, libc::SIG_IGN) };
    let original = mode();
    {
        let mut screen = Terminal::enter()?;
        assert!(screen.keys());
        assert_eq!(mode(), 0);
        unsafe { libc::raise(libc::SIGTSTP) };
        assert!(!screen.wait(Duration::ZERO)?);
        assert!(screen.keys());
        assert_eq!(mode(), 0);
        assert!(!screen.wait(Duration::ZERO)?);
    }
    assert_eq!(mode(), original);
    Ok(())
}
