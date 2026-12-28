//! Select the OS implementation at compile time. The scheduler owns the queue
//! protocol, deadlines and fallback polling. The platform supplies measurements,
//! a system-wide monotonic clock, a per-user directory and release notifications.
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{child_usage, monotonic, online_cpus, queue_dir, sensors, Watch};

#[cfg(not(target_os = "macos"))]
compile_error!("devq currently requires macOS");

// Normalized totals for all reaped children of this process.
pub struct ChildUsage {
    pub seconds: f64,
    pub peak_mib: u64,
}

// Four wrapping counters with idle ticks at index two. The admission gate
// persists this format for other invocations, including older versions.
pub type Ticks = [u32; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanIssue {
    Unreadable,
    Capacity,
    Deadline,
}

pub struct Reading {
    pub seconds: f64,
    pub rss: u64,
    pub issue: Option<ScanIssue>,
    pub processes: usize,
    pub micros: u64,
}
