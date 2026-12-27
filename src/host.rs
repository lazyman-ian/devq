//! Darwin measurements. Keep OS handles local to a sample, including in watch mode.
use serde_json::{json, Value};
use std::{collections::HashSet, mem, ptr, sync::OnceLock, time::Duration};

extern "C" {
    fn mach_timebase_info(rate: *mut [u32; 2]) -> i32;
    fn mach_host_self() -> u32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
}

#[cfg(feature = "fixtures")]
fn fixture() -> Option<Value> {
    let path = std::env::var_os("DEVQ_FIXTURE_HOST")?;
    Some(
        serde_json::from_slice(&std::fs::read(path).expect("read test sensor"))
            .expect("parse test sensor"),
    )
}
struct Host(u32);
impl Host {
    fn open() -> Self {
        Self(unsafe { mach_host_self() })
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            mach_port_deallocate(mach_task_self_, self.0);
        }
    }
}

pub fn capacity() -> (usize, u64) {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        if let (Some(cpu), Some(ram)) = (v["cores"].as_u64(), v["ram_mib"].as_u64()) {
            return (cpu as usize, ram);
        }
    }
    // SAFETY: sysconf takes no pointers.
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize;
    (cores, memory_mib(c"hw.memsize"))
}

fn memory_mib(name: &std::ffi::CStr) -> u64 {
    // SAFETY: the kernel receives a live buffer with its actual byte count.
    let mut bytes = 0u64;
    let mut size = mem::size_of_val(&bytes);
    unsafe {
        if libc::sysctlbyname(
            name.as_ptr(),
            ptr::addr_of_mut!(bytes).cast(),
            &mut size,
            ptr::null_mut(),
            0,
        ) != 0
            || size != 8
        {
            bytes = 0;
        }
        bytes >> 20
    }
}

pub type Ticks = [u32; 4];

pub fn cpu_ticks() -> Option<Ticks> {
    let host = Host::open();
    let (mut cpus, mut words, mut data) = (0, 0, ptr::null_mut());
    let mut ticks = [0u32; 4];
    // SAFETY: Mach returns an out-of-line allocation with the reported word count.
    // Validate its dimensions before indexing and release exactly that allocation.
    unsafe {
        let rc = libc::host_processor_info(
            host.0,
            libc::PROCESSOR_CPU_LOAD_INFO,
            &mut cpus,
            &mut data,
            &mut words,
        );
        if rc == 0 && !data.is_null() {
            let ok = (1..=4096).contains(&cpus) && words == cpus * 4;
            if ok {
                for (i, word) in std::slice::from_raw_parts(data, words as usize)
                    .iter()
                    .enumerate()
                {
                    ticks[i % 4] = ticks[i % 4].wrapping_add(*word as u32);
                }
            }
            libc::vm_deallocate(mach_task_self_, data as usize, words as usize * 4);
            if ok {
                return Some(ticks);
            }
        }
        words = 4;
        (libc::host_statistics(
            host.0,
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut words,
        ) == 0
            && words == 4)
            .then_some(ticks)
    }
}

pub fn cpu_percent(before: Option<Ticks>, after: Option<Ticks>) -> Option<f64> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return v["cpu_pct"].as_f64();
    }
    let (a, b) = (before?, after?);
    let diff: [u64; 4] = std::array::from_fn(|i| b[i].wrapping_sub(a[i]) as u64);
    let total = diff.iter().sum::<u64>();
    // Round the computed percentage directly to one decimal as CPython does.
    (total > 0).then(|| {
        format!("{:.1}", 100.0 * (1.0 - diff[2] as f64 / total as f64))
            .parse()
            .unwrap()
    })
}

pub fn memory_level() -> Option<&'static str> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return match v["memory"].as_str() {
            Some("normal") => Some("normal"),
            Some("warning") => Some("warning"),
            Some("critical") => Some("critical"),
            _ => None,
        };
    }

    let mut level: i32 = 0;
    let mut size = mem::size_of_val(&level);
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut level as *mut i32).cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size != 4 {
        return None;
    }
    match level {
        1 => Some("normal"),
        2 => Some("warning"),
        4 => Some("critical"),
        _ => None,
    }
}

pub fn vm_snapshot() -> Option<(u64, u64)> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return v["available_mib"].as_u64().zip(v["swapouts"].as_u64());
    }

    let host = Host::open();
    // SAFETY: bound kernel output to the local ABI struct and check revision.
    unsafe {
        let mut vm: libc::vm_statistics64 = mem::zeroed();
        let mut size = (mem::size_of_val(&vm) / 4) as u32;
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        if page <= 0
            || libc::host_statistics64(
                host.0,
                libc::HOST_VM_INFO64,
                ptr::addr_of_mut!(vm).cast(),
                &mut size,
            ) != 0
            || size < 36
        {
            return None;
        }
        let pages =
            vm.free_count as u64 + std::cmp::min(vm.inactive_count, vm.external_page_count) as u64;
        Some((
            (pages * page as u64) >> 20,
            vm.swapouts.saturating_mul(page as u64) >> 20,
        ))
    }
}

type Obj = *mut libc::c_void;
#[link(name = "objc")]
extern "C" {
    fn objc_autoreleasePoolPush() -> Obj;
    fn objc_autoreleasePoolPop(pool: Obj);
    fn objc_getClass(name: *const libc::c_char) -> Obj;
    fn sel_registerName(name: *const libc::c_char) -> Obj;
    fn objc_msgSend();
}

pub fn thermal_level() -> Option<&'static str> {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return match v["thermal"].as_str() {
            Some("nominal") => Some("nominal"),
            Some("fair") => Some("fair"),
            Some("serious") => Some("serious"),
            Some("critical") => Some("critical"),
            _ => None,
        };
    }

    // Lazy load Foundation only for metrics. The hook/classifier never needs it.
    static LOADED: OnceLock<bool> = OnceLock::new();
    // SAFETY: both Objective-C methods take no arguments beyond self and _cmd.
    // NSProcessInfo.processInfo returns id and thermalState returns NSInteger.
    unsafe {
        if !*LOADED.get_or_init(|| {
            !libc::dlopen(
                c"/System/Library/Frameworks/Foundation.framework/Foundation".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
            .is_null()
        }) {
            return None;
        }
        let pool = objc_autoreleasePoolPush();
        let class = objc_getClass(c"NSProcessInfo".as_ptr());
        let process: unsafe extern "C" fn(Obj, Obj) -> Obj =
            mem::transmute(objc_msgSend as *const ());
        let state: unsafe extern "C" fn(Obj, Obj) -> isize =
            mem::transmute(objc_msgSend as *const ());
        let obj = process(class, sel_registerName(c"processInfo".as_ptr()));
        let result = if obj.is_null() {
            None
        } else {
            match state(obj, sel_registerName(c"thermalState".as_ptr())) {
                0 => Some("nominal"),
                1 => Some("fair"),
                2 => Some("serious"),
                3 => Some("critical"),
                _ => None,
            }
        };
        objc_autoreleasePoolPop(pool);
        result
    }
}

pub fn sample(before: Option<Ticks>) -> (Option<Ticks>, Value) {
    #[cfg(feature = "fixtures")]
    if let Some(v) = fixture() {
        return (
            cpu_ticks(),
            json!({"cpu_pct":v["cpu_pct"],"memory":v["memory"],"thermal":v["thermal"]}),
        );
    }

    let pause = || std::thread::sleep(Duration::from_millis(250));
    let first = before.or_else(|| {
        let t = cpu_ticks();
        if t.is_some() {
            pause()
        }
        t
    });
    let mut end = cpu_ticks();
    for _ in 0..4 {
        if first.is_none() || first != end || crate::check_cancel().is_err() {
            break;
        }
        pause();
        end = cpu_ticks();
    }
    (
        end,
        json!({"cpu_pct":cpu_percent(first,end),"memory":memory_level(),"thermal":thermal_level()}),
    )
}

// Reuse the traversal buffers across samples. Each rusage call includes
// both the process and its reaped children. Live children are counted below.
#[derive(Default)]
pub struct ProcessTree {
    next: Vec<i32>,
    seen: HashSet<i32>,
    previous_cpu: f64,
    pub retries: usize,
}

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

impl ProcessTree {
    pub fn sample(&mut self, pid: i32) -> Reading {
        // A syscall can overrun the soft deadline. Keep the common path to
        // a clock check per eight processes.
        use std::time::Duration;
        // A large tree can exhaust the normal allowance. Spend up to
        // three extra milliseconds only after seeing a wide tree.
        let budget = Duration::from_millis(if self.seen.len() >= 64 { 8 } else { 5 });
        let mut read = self.scan(pid, budget);
        // A child can disappear between enumeration and rusage, or be
        // reaped between reading parent and child. Retry once in the same
        // time budget. A persistent reset still invalidates this interval.
        let remaining = budget.saturating_sub(Duration::from_micros(read.micros));
        if (read.issue == Some(ScanIssue::Unreadable)
            || (read.issue.is_none() && read.seconds < self.previous_cpu))
            && remaining.as_micros() > 2 * u128::from(read.micros.max(100))
        {
            self.retries += 1;
            let mut retry = self.scan(pid, remaining);
            retry.micros += read.micros;
            retry.processes = retry.processes.max(read.processes);
            retry.rss = retry.rss.max(read.rss);
            if retry.issue.is_none() {
                read = retry
            } else {
                read.micros = retry.micros
            }
        }
        self.previous_cpu = if read.issue.is_none() {
            read.seconds
        } else {
            0.
        };
        read
    }

    fn scan(&mut self, pid: i32, budget: std::time::Duration) -> Reading {
        const MAX: usize = 512;
        let start = std::time::Instant::now();
        static SECONDS_PER_TICK: OnceLock<f64> = OnceLock::new();
        let scale = SECONDS_PER_TICK.get_or_init(|| {
            // SAFETY: Darwin fills the two timebase fields in this local buffer.
            let mut rate = [0; 2];
            unsafe { mach_timebase_info(&mut rate) };
            rate[0] as f64 / rate[1] as f64 / 1e9
        });
        self.next.clear();
        self.seen.clear();
        self.next.push(pid);
        let (mut ticks, mut rss, mut issue) = (0u64, 0u64, None);
        let mut children = [0i32; 256];
        while let Some(p) = self.next.pop() {
            if self.seen.len() >= MAX {
                issue = Some(ScanIssue::Capacity);
                break;
            }
            if self.seen.len().is_multiple_of(8) && start.elapsed() >= budget {
                issue = Some(ScanIssue::Deadline);
                break;
            }
            if !self.seen.insert(p) {
                continue;
            }
            // SAFETY: the flavor matches this rusage buffer. The child API
            // takes bytes and returns a PID count, bounded before slicing.
            unsafe {
                let mut info: libc::rusage_info_v1 = mem::zeroed();
                if libc::proc_pid_rusage(p, libc::RUSAGE_INFO_V1, ptr::addr_of_mut!(info).cast())
                    != 0
                {
                    issue = Some(ScanIssue::Unreadable);
                    continue;
                }
                ticks += info.ri_user_time
                    + info.ri_system_time
                    + info.ri_child_user_time
                    + info.ri_child_system_time;
                rss += info.ri_resident_size;
                let n = libc::proc_listchildpids(
                    p,
                    children.as_mut_ptr().cast(),
                    mem::size_of_val(&children) as i32,
                );
                if n < 0 {
                    issue = Some(ScanIssue::Unreadable);
                    continue;
                }
                let count = n as usize;
                if count >= children.len() || count + self.next.len() + self.seen.len() > MAX {
                    issue = Some(ScanIssue::Capacity);
                    break;
                }
                self.next.extend_from_slice(&children[..count]);
            }
        }
        Reading {
            seconds: ticks as f64 * scale,
            rss,
            issue,
            processes: self.seen.len(),
            micros: start.elapsed().as_micros() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrap_and_missing_sample() {
        assert_eq!(
            cpu_percent(Some([0; 4]), Some([1099, 0, 901, 0])),
            Some(54.9)
        );
        assert_eq!(
            cpu_percent(Some([u32::MAX - 2, 0, 0, 0]), Some([2, 0, 15, 0])),
            Some(25.0)
        );
        assert_eq!(cpu_percent(None, Some([0; 4])), None);
        assert_eq!(cpu_percent(Some([1; 4]), Some([1; 4])), None);
    }
    #[test]
    fn tree_reads_cpu_and_resident_bytes() {
        let mut tree = ProcessTree::default();
        let pid = std::process::id() as i32;
        let read = tree.sample(pid);
        assert!(read.seconds > 0. && read.rss > 0);
        assert_eq!(tree.sample(i32::MAX).issue, Some(ScanIssue::Unreadable));
        assert_eq!(
            tree.scan(pid, std::time::Duration::ZERO).issue,
            Some(ScanIssue::Deadline)
        );
        assert!(tree.sample(pid).rss > 0);
    }

    #[test]
    fn host_counters() {
        assert_eq!(memory_mib(c"hw.devq_missing_sensor"), 0);
        let (cores, ram) = capacity();
        assert!(cores > 0 && ram > 0);
        assert!(vm_snapshot().is_some_and(|s| s.0 > 0));
        assert!(cpu_ticks().is_some());
        assert!(thermal_level().is_some());
    }
}
