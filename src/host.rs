//! Darwin measurements. Keep OS handles local to a sample, including in watch mode.
use serde_json::{json, Value};
use std::{collections::HashSet, mem, ptr, sync::OnceLock, time::Duration};

extern "C" {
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

pub fn tree_rss(pid: i32) -> (u64, bool) {
    let mut next = vec![pid];
    let mut seen = HashSet::new();
    let mut partial = false;
    let mut total = 0u64;
    let mut children = [0i32; 256];
    while seen.len() < 512 {
        let Some(p) = next.pop() else { break };
        if p <= 0 || !seen.insert(p) {
            continue;
        }
        // SAFETY: pass byte sizes for both Darwin buffers, never index past the capacity.
        unsafe {
            let mut info: libc::proc_taskinfo = mem::zeroed();
            let len = mem::size_of_val(&info) as i32;
            if libc::proc_pidinfo(
                p,
                libc::PROC_PIDTASKINFO,
                0,
                ptr::addr_of_mut!(info).cast(),
                len,
            ) != len
            {
                partial = true;
                continue;
            }
            total = total.saturating_add(info.pti_resident_size);
            let n = libc::proc_listchildpids(
                p,
                children.as_mut_ptr().cast(),
                mem::size_of_val(&children) as i32,
            );
            partial |= n < 0 || n >= children.len() as i32;
            next.extend_from_slice(&children[..n.clamp(0, children.len() as i32) as usize]);
        }
    }
    (total, partial || !next.is_empty())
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
    fn host_counters() {
        assert!(vm_snapshot().is_some_and(|s| s.0 > 0));
        assert!(cpu_ticks().is_some());
        assert!(thermal_level().is_some());
    }
}
