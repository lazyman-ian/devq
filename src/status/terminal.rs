//! Terminal ownership for the live display. Pipes and snapshots never enter it.
use crate::child;
use std::{
    io::{self, Write},
    os::fd::RawFd,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static SUSPEND: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);
extern "C" fn notify(signal: i32) {
    if signal == libc::SIGWINCH {
        RESIZED.store(true, Ordering::Relaxed);
    } else {
        SUSPEND.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Terminal {
    saved: Option<libc::termios>,
    previous: Option<[libc::sigaction; 2]>,
    display: Display,
}

#[derive(Default)]
struct Display {
    size: (usize, usize),
    frame: String,
}

impl Display {
    fn paint(
        &mut self,
        out: &mut impl Write,
        size: (usize, usize),
        frame: String,
    ) -> io::Result<()> {
        if self.frame.is_empty() || self.size != size {
            write!(out, "\x1b[H{frame}\x1b[J")?;
        } else {
            // Each row is independently styled. Absolute positioning lets us
            // skip unchanged rows without scrolling, even on the last line.
            let mut old = self.frame.split(ROW_BREAK);
            let mut row = 1;
            for line in frame.split(ROW_BREAK) {
                if old.next() != Some(line) {
                    write!(out, "\x1b[{row};1H{line}\x1b[K")?;
                }
                row += 1;
            }
            if old.next().is_some() {
                write!(out, "\x1b[{row};1H\x1b[J")?;
            }
        }
        self.size = size;
        self.frame = frame;
        Ok(())
    }
}

pub(super) const ROW_BREAK: &str = "\x1b[K\r\n";

// A detached process can inherit a TTY without owning it. An unknown
// foreground group must never grant screen or keyboard access.
pub(super) fn foreground(fd: RawFd) -> bool {
    unsafe { libc::tcgetpgrp(fd) == libc::getpgrp() }
}

fn enable_keys() -> Option<libc::termios> {
    if !foreground(libc::STDIN_FILENO) || !foreground(libc::STDOUT_FILENO) {
        return None;
    }
    unsafe {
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
    pub(super) fn enter() -> io::Result<Self> {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous: [libc::sigaction; 2] = unsafe { std::mem::zeroed() };
        action.sa_sigaction = notify as *const () as usize;
        if unsafe { libc::sigaction(libc::SIGTSTP, &action, &mut previous[0]) } != 0 {
            return Err(io::Error::last_os_error());
        }
        action.sa_flags = libc::SA_RESTART;
        if unsafe { libc::sigaction(libc::SIGWINCH, &action, &mut previous[1]) } != 0 {
            let error = io::Error::last_os_error();
            unsafe { libc::sigaction(libc::SIGTSTP, &previous[0], std::ptr::null_mut()) };
            return Err(error);
        }
        let session = Self {
            saved: enable_keys(),
            previous: Some(previous),
            display: Display::default(),
        };
        screen(b"\x1b[?1049h\x1b[?25l")?;
        Ok(session)
    }

    pub(super) fn keys(&self) -> bool {
        self.saved.is_some()
    }

    pub(super) fn paint(
        &mut self,
        out: &mut impl Write,
        size: (usize, usize),
        frame: String,
    ) -> io::Result<()> {
        // A pane can shrink and expand back to its original size between samples.
        if RESIZED.swap(false, Ordering::Relaxed) {
            self.display.frame.clear();
        }
        self.display.paint(out, size, frame)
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
        unsafe {
            libc::sigaction(libc::SIGWINCH, &previous[1], std::ptr::null_mut());
            libc::sigaction(libc::SIGTSTP, &previous[0], std::ptr::null_mut());
        }
    }

    pub(super) fn wait(&mut self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        while child::received().is_none() {
            if SUSPEND.swap(false, Ordering::Relaxed) {
                // Restore the shell before stopping, and repaint on fg.
                self.leave();
                unsafe { libc::raise(libc::SIGTSTP) };
                if !foreground(libc::STDOUT_FILENO) || child::received().is_some() {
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
                    1 if key == 12 => {
                        // Ctrl-L requests a full repaint at the next sample.
                        self.display.frame.clear();
                        continue;
                    }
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

#[test]
fn repaint_only_changed_rows_and_clear_stale_text() {
    let mut screen = Display::default();
    let mut paint = |cols, lines: &[&str]| {
        let mut bytes = Vec::new();
        screen
            .paint(&mut bytes, (cols, 24), lines.join(ROW_BREAK))
            .unwrap();
        String::from_utf8(bytes).unwrap()
    };
    let full = ["header", "long text", "footer"];
    assert_eq!(
        paint(80, &full),
        format!("\x1b[H{}\x1b[J", full.join(ROW_BREAK))
    );
    assert_eq!(paint(80, &full), "");
    assert_eq!(paint(80, &["header", "x", "footer"]), "\x1b[2;1Hx\x1b[K");
    assert_eq!(paint(80, &["header", ""]), "\x1b[2;1H\x1b[K\x1b[3;1H\x1b[J");
    assert_eq!(
        paint(80, &["header", "", "footer"]),
        "\x1b[3;1Hfooter\x1b[K"
    );
    assert_eq!(
        paint(38, &full),
        format!("\x1b[H{}\x1b[J", full.join(ROW_BREAK))
    );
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
        let mut output = Vec::new();
        screen.paint(&mut output, (80, 24), "same".into())?;
        output.clear();
        unsafe { libc::raise(libc::SIGWINCH) };
        screen.paint(&mut output, (80, 24), "same".into())?;
        assert_eq!(output, b"\x1b[Hsame\x1b[J");
        unsafe { libc::raise(libc::SIGTSTP) };
        assert!(!screen.wait(Duration::ZERO)?);
        assert!(screen.keys());
        assert_eq!(mode(), 0);
        assert!(!screen.wait(Duration::ZERO)?);
    }
    assert_eq!(mode(), original);
    Ok(())
}
