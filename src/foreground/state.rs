//! One stable gate, one atomically replaced table. A gate descriptor is never
//! inherited by the command. A process exit does not erase an occupied row.
use super::plan::{self, Plan};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const CAP: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Owner {
    pub pid: u32,
    start: (u64, u64),
}
impl Owner {
    pub fn read(pid: u32) -> io::Result<Self> {
        Self::info(pid).map(|p| p.0)
    }
    pub(super) fn ancestor(self) -> bool {
        let mut pid = std::process::id();
        while pid > 1 {
            let Ok((current, parent)) = Self::info(pid) else {
                return false;
            };
            if self == current {
                return true;
            }
            if pid == parent {
                break;
            }
            pid = parent;
        }
        false
    }
    fn info(pid: u32) -> io::Result<(Self, u32)> {
        // SAFETY: proc_pidinfo receives an exact-size buffer for PROC_PIDTBSDINFO.
        let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let len = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let n = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                0,
                data.as_mut_ptr().cast(),
                len,
            )
        };
        if n != len {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel filled the complete structure.
        let p = unsafe { data.assume_init() };
        Ok((
            Self {
                pid,
                start: (p.pbi_start_tvsec, p.pbi_start_tvusec),
            },
            p.pbi_ppid,
        ))
    }

    // A PID born after the child's handoff cannot be the original child.
    // Use Darwin absolute ticks on both sides so wall clock adjustments
    // cannot turn a live child into a stale reservation.
    fn launch_gone(pid: i32, written_at: u64) -> bool {
        if pid <= 0 || written_at == 0 {
            return false;
        }
        let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        // SAFETY: the buffer matches the requested kernel layout.
        if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) }
            == 0
        {
            // SAFETY: the kernel filled the buffer on success.
            unsafe { usage.assume_init() }.ri_proc_start_abstime > written_at
        } else {
            Self::read(pid as u32).is_err_and(|err| err.raw_os_error() == Some(libc::ESRCH))
        }
    }

    pub fn gone(self) -> bool {
        match Self::read(self.pid) {
            Ok(now) => now != self,
            Err(e) => e.raw_os_error() == Some(libc::ESRCH),
        }
    }
}

#[test]
fn handoff_clock_and_kernel_start_time_share_units() {
    let pid = std::process::id() as i32;
    // SAFETY: this reads the same Darwin clock used in the child.
    #[allow(deprecated)]
    let now = unsafe { libc::mach_absolute_time() };
    assert!(!Owner::launch_gone(pid, now));
    assert!(Owner::launch_gone(pid, 1));
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub id: u64,
    pub owner: Owner,
    pub plan: Plan,
    pub workers: u32,
    #[serde(default)]
    pub cold: bool,
    #[serde(default)]
    pub cores: u32,
    // The actual grant stays immutable. Only a fully sampled live owner
    // may publish a lower current claim for future admissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<(u32, u64)>,
    pub child: Option<Owner>,
    #[serde(default)]
    pub handoff: bool,
    #[serde(default)]
    pub observed_ms: Option<u64>,
    pub bypass: u8,
    pub reason: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub since_ms: Option<u64>,
}

impl Entry {
    pub(super) fn reservation(&self) -> (u32, u64) {
        let Some(b) = &self.plan.budget else {
            return (0, 0);
        };
        if self.plan.pressure {
            return (self.claim.map_or(self.workers, |c| c.0), b.mib);
        }
        let grant = (self.cores.max(self.workers), b.mib);
        match self.claim {
            None => grant,
            Some(claim)
                if self.observed_ms.is_some_and(|at| {
                    super::display::now_ms()
                        .checked_sub(at)
                        .is_some_and(|age| age < 12_000)
                }) && Owner::read(self.owner.pid).ok() == Some(self.owner) =>
            {
                claim
            }
            // Never borrow against an observer that can no longer see a burst.
            Some((cpu, ram)) => (cpu.max(grant.0), ram.max(grant.1)),
        }
    }

    // Live headroom and fixed reservations have the same queue priority
    // and status label. Only the wake-up dependencies differ.
    pub(super) fn reason(&self) -> &str {
        match self.reason.as_str() {
            "headroom" => "reserved",
            reason => reason,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    // Serialized first so read-only tool checks can verify just this header.
    pub profile: String,
    pub format: u32,
    pub generation: u64,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap: Option<crate::scheduler::SwapWindow>,
    pub ticks: Option<(f64, crate::host::Ticks)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<(f64, crate::host::Ticks)>,
    pub pools: BTreeMap<String, u32>,
    pub active: Vec<Entry>,
    pub waiting: Vec<Entry>,
}

impl State {
    pub fn verify(&self, profile: &str) -> Result<()> {
        ensure!(
            self.format == 1 && self.profile == profile,
            "inactive distribution or missing required plugins"
        );
        Ok(())
    }
    pub fn snapshot(&self) -> serde_json::Value {
        use serde_json::json;
        let brief = |row: &Entry| {
            json!({"id":row.id,"locks":row.plan.locks.len(),
            "workers":row.workers,"reason":row.reason(),"child":row.child.is_some(),
            "unverified":row.owner.gone()})
        };
        json!({"generation":self.generation,"revision":self.revision,
            "active":self.active.iter().map(brief).collect::<Vec<_>>(),
            "waiting":self.waiting.iter().map(brief).collect::<Vec<_>>()})
    }
}

pub(super) fn directory() -> Result<PathBuf> {
    #[cfg(feature = "fixtures")]
    {
        let base = PathBuf::from(
            std::env::var_os("DEVQ_FIXTURE_LOCK").context("expected isolated fixture lock")?,
        );
        ensure!(base.is_absolute(), "fixture path must be absolute");
        Ok(base.with_file_name("devq-profile"))
    }
    #[cfg(all(not(feature = "fixtures"), feature = "isolated-cli"))]
    {
        Ok(crate::home().join(".test-queue"))
    }
    #[cfg(all(not(feature = "fixtures"), not(feature = "isolated-cli")))]
    {
        // Use the same OS-resolved per-user root as the installed runner.
        // Sandboxed clients can update this table without home write access.
        Ok(crate::platform::queue_dir()?.join("devq-foreground"))
    }
}

fn open(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create_new(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // Atomic replacement can unlink a previously opened read snapshot.
    if !meta.is_file() || meta.nlink() > 1 || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe queue file",
        ));
    }
    Ok(file)
}

pub(super) fn initialize(
    root: &Path,
    profile: String,
    pools: BTreeMap<String, u32>,
    automatic: bool,
) -> Result<()> {
    let parent = root.parent().context("invalid queue directory")?;
    let temp = tempfile::Builder::new()
        .prefix(".devq-init-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    open(&temp.path().join("gate"), true)?;
    let state = State {
        format: 1,
        profile,
        generation: 1,
        revision: 0,
        swap: None,
        ticks: None,
        baseline: None,
        pools,
        active: vec![],
        waiting: vec![],
    };
    save(temp.path(), &state)?;
    // Publish a complete state atomically, even when the first calls race.
    let from = std::ffi::CString::new(temp.path().as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(root.as_os_str().as_bytes())?;
    // SAFETY: both paths are live nul-terminated strings, never replace a queue.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        let e = io::Error::last_os_error();
        if !automatic || e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e).context("profile already exists or cannot be created");
        }
    }
    Ok(())
}

pub(super) fn configure(root: &Path, profile: String, args: &[String]) -> Result<i32> {
    if let [op, id, confirmation] = args {
        if op == "resolve" && confirmation == "--confirmed-stopped" {
            let id = id.parse::<u64>()?;
            let store = Store::open(root)?;
            let snapshot = store.read()?;
            // A replacement executable may need to drain the old profile.
            // Recovery verifies the stored format and never activates a profile.
            let entry = snapshot
                .active
                .iter()
                .find(|e| e.id == id)
                .context("unknown permit")?;
            ensure!(
                if entry.handoff {
                    store.stopped(entry)
                } else {
                    entry.owner.gone() && entry.child.is_none_or(Owner::gone)
                },
                "owner or child still present or cannot be verified"
            );
            let mut txn = store.begin(None)?;
            ensure!(
                txn.state.revision == snapshot.revision
                    && txn.state.generation == snapshot.generation
                    && txn.state.profile == snapshot.profile,
                "state changed during verification"
            );
            txn.state.active.retain(|e| e.id != id);
            txn.commit()?;
            store.disarm(id);
            return Ok(0);
        }
    }
    let (verb, mut options) = args
        .split_first()
        .context("expected profile init or switch")?;
    let mut pools = BTreeMap::new();
    while let [key, s, rest @ ..] = options {
        ensure!(key == "--pool", "expected --pool name=count");
        let (name, n) = plan::pool(s)?;
        ensure!(
            pools.insert(name.to_owned(), n).is_none() && pools.len() <= 32,
            "duplicate or excessive pool"
        );
        options = rest;
    }
    ensure!(options.is_empty(), "incomplete pool request");
    if verb == "init" {
        initialize(root, profile, pools, false)?;
    } else {
        ensure!(verb == "switch", "expected profile init or switch");
        let store = Store::open(root)?;
        super::admit::reap(&store, &store.read()?, None)?;
        let mut txn = store.begin(None)?;
        ensure!(
            txn.state.active.is_empty() && txn.state.waiting.is_empty(),
            "busy: drain all tasks before switching"
        );
        txn.state.generation = txn
            .state
            .generation
            .checked_add(1)
            .context("generation exhausted")?;
        txn.state.pools = pools;
        txn.state.ticks = None;
        txn.state.baseline = None;
        txn.state.profile = profile;
        txn.commit()?;
    }
    Ok(0)
}

pub(super) struct Store<'a> {
    root: &'a Path,
    gate: File,
}
pub(super) struct Transaction<'a> {
    store: &'a Store<'a>,
    pub state: State,
}

fn save(root: &Path, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "state size exceeded");
    let mut f = tempfile::NamedTempFile::new_in(root)?;
    f.write_all(&bytes)?;
    f.persist(root.join("state.json"))?;
    Ok(())
}

impl<'a> Store<'a> {
    pub fn validate(root: &Path) -> Result<()> {
        let meta = root.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() },
            "unsafe profile directory"
        );
        Ok(())
    }
    pub fn open(root: &'a Path) -> Result<Self> {
        Self::validate(root)?;
        Ok(Self {
            root,
            gate: open(&root.join("gate"), false)?,
        })
    }
    pub fn read(&self) -> Result<State> {
        let mut bytes = Vec::with_capacity(1024);
        open(&self.root.join("state.json"), false)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "state size exceeded");
        let state: State = serde_json::from_slice(&bytes).context("unreadable foreground state")?;
        ensure!(
            state.format == 1 && state.active.len() + state.waiting.len() <= CAP,
            "invalid foreground state"
        );
        Ok(state)
    }
    pub fn verify_header(root: &Path, profile: &str) -> Result<()> {
        Self::validate(root)?;
        // Plugin identities are restricted to ASCII tokens. Check the complete
        // delimiter to prevent accepting a longer or differently versioned ID.
        let expected = format!("{{\"profile\":\"{profile}\",\"format\":1,");
        let mut buf = vec![0u8; expected.len()];
        open(&root.join("state.json"), false)?.read_exact(&mut buf)?;
        ensure!(
            buf == expected.as_bytes(),
            "inactive distribution or missing required plugins"
        );
        Ok(())
    }
    fn receipt(&self, id: u64) -> PathBuf {
        self.root.join(format!("launch-{id}"))
    }

    // Record the PID before exec. A parent dying before this write may
    // allow a peer to reclaim the grant, so check parentage *after* writing.
    // A process orphaned before publication must never run user code.
    pub fn arm(&self, id: u64, command: &mut std::process::Command) -> io::Result<File> {
        use std::os::unix::process::CommandExt;
        let receipt = open(&self.receipt(id), true)?;
        let fd = receipt.as_raw_fd();
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: the caller keeps receipt open through spawn. Only
        // async-signal-safe operations are permitted between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // The libc binding is deprecated in favor of the mach2 crate.
                // Read Darwin's raw clock directly without allocating after fork.
                #[allow(deprecated)]
                let written_at = libc::mach_absolute_time();
                let mut bytes = [0u8; 12];
                bytes[..4].copy_from_slice(&libc::getpid().to_ne_bytes());
                bytes[4..].copy_from_slice(&written_at.to_ne_bytes());
                if libc::write(fd, bytes.as_ptr().cast(), bytes.len()) != bytes.len() as isize
                    || libc::getppid() != parent
                {
                    return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                }
                Ok(())
            });
        }
        Ok(receipt)
    }
    pub fn disarm(&self, id: u64) {
        let _ = std::fs::remove_file(self.receipt(id));
    }
    pub fn stopped(&self, e: &Entry) -> bool {
        if !e.owner.gone() {
            return false;
        }
        if let Some(child) = e.child {
            return child.gone();
        }
        if !e.handoff {
            return false;
        }
        let file = match open(&self.receipt(e.id), false) {
            Ok(file) => file,
            Err(err) => return err.kind() == io::ErrorKind::NotFound,
        };
        // A short write aborts before exec. Verify EOF, since one short
        // read alone cannot distinguish an aborted write from a live launch.
        let mut buf = Vec::with_capacity(13);
        match file.take(13).read_to_end(&mut buf) {
            Ok(0..=11) => true,
            Ok(12) => Owner::launch_gone(
                i32::from_ne_bytes(buf[..4].try_into().unwrap()),
                u64::from_ne_bytes(buf[4..12].try_into().unwrap()),
            ),
            _ => false,
        }
    }
    pub fn watch(&self) -> io::Result<crate::platform::Watch> {
        crate::platform::Watch::register(std::iter::once(self.gate.try_clone()))
    }
    pub fn begin(&self, wait: Option<crate::scheduler::Wait>) -> Result<Transaction<'_>> {
        let mode = if wait.is_some_and(crate::scheduler::Wait::timed) {
            libc::LOCK_EX | libc::LOCK_NB
        } else {
            libc::LOCK_EX
        };
        loop {
            if let Some(w) = wait {
                w.check()?;
            }
            // SAFETY: the descriptor remains open until the guard is dropped.
            if unsafe { libc::flock(self.gate.as_raw_fd(), mode) } == 0 {
                break;
            }
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if e.kind() != io::ErrorKind::WouldBlock {
                return Err(e.into());
            }
            std::thread::sleep(Duration::from_secs_f64(
                wait.map_or(0.001, |w| w.bound(0.001)),
            ));
        }
        let state = match self.read() {
            Ok(s) => s,
            Err(e) => {
                self.unlock();
                return Err(e);
            }
        };
        Ok(Transaction { store: self, state })
    }
    fn unlock(&self) {
        // SAFETY: release our lock while the watch may still share this descriptor.
        unsafe {
            libc::flock(self.gate.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
impl Transaction<'_> {
    pub fn commit(self) -> Result<()> {
        self.publish(true)
    }
    // Binding a child or appending a waiter cannot free a resource.
    pub fn publish(mut self, may_release: bool) -> Result<()> {
        ensure!(
            self.state.active.len() + self.state.waiting.len() <= CAP,
            "queue capacity exceeded"
        );
        self.state.revision = self
            .state
            .revision
            .checked_add(1)
            .context("revision exhausted")?;
        let notify = may_release && !self.state.waiting.is_empty();
        save(self.store.root, &self.state)?;
        let store = self.store;
        drop(self);
        // SAFETY: null means update timestamps. Notifications are only hints.
        if notify {
            unsafe {
                libc::futimens(store.gate.as_raw_fd(), std::ptr::null());
            }
        }
        Ok(())
    }
}
impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        self.store.unlock();
    }
}
