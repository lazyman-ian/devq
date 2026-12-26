"""Black-box lifecycle checks for a devq --features fixtures executable.

Usage: python3 -B tests/queue_compat.py /path/to/devq-fixture [-v]
The binary must honor the isolated lock and sensor paths. All child processes
are local fixture programs. No live build, network, device, or Git write occurs.
"""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time
import unittest


SCRIPT = Path(sys.argv.pop(1)).resolve(strict=True) if __name__ == "__main__" else None
HISTORY = dict(enabled=True, window=12, days=30, min_samples=3, recheck_seconds=1,
               light_mib=768, heavy_mib=1536, light_seconds=10, heavy_seconds=30,
               light_cores=1.2, heavy_cores=1.75, reserve_mib=8192,
               cold_light_mib=768, cold_heavy_mib=4096, padding_pct=25,
               swap_burst_mib=128, swap_hold_seconds=10)


def profile_key(cwd, args, kind):
    payload = json.dumps(["usage-v1", str(cwd), kind, args], separators=(",", ":"))
    return hashlib.sha256(payload.encode()).hexdigest()


def atomic_json(path, value):
    staged = path.with_suffix(".tmp")
    staged.write_text(json.dumps(value))
    staged.replace(path)


@unittest.skipUnless(sys.platform == "darwin", "native macOS lockf")
class QueueTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="devq-fixture-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.children = []
        self.home = self.root / "home"
        self.log = self.home / ".local/state/dev-limit/timings.jsonl"
        self.config = self.home / ".config/devq/config.json"
        self.config.parent.mkdir(parents=True)
        self.lock = self.root / "queue.lock"
        self.host = self.root / "sensor.json"
        self.set_sensor(60)
        self.configure()
        # Stop before launching anything if this is a release binary.
        policy = self.inspect("--show-policy")
        self.assertEqual(policy["lock_file"], str(self.lock), "requires --features fixtures")
        self.assertEqual(policy["timing_logs"][0], str(self.log))

    def configure(self, heavy=1, adaptive=False):
        data = dict(workers=3, light_jobs=2, heavy_jobs=2 if adaptive else heavy)
        if adaptive:
            data["adaptive"] = dict(enabled=True, max_heavy=3, expand_below=55,
                                    reduce_at=70, busy_at=85, stable_seconds=2)
            if adaptive == 2:
                data["adaptive"]["history"] = HISTORY
        atomic_json(self.config, data)

    def set_sensor(self, cpu, available=32000):
        atomic_json(self.host, dict(available_mib=available, swapouts=0, memory="normal",
                                    thermal="nominal", cpu_pct=cpu))

    def environment(self):
        # Drop any outer queue's lane, worker caps and user config overrides.
        return dict(HOME=str(self.home), PATH=os.environ["PATH"], TMPDIR=str(self.root),
                    DEVQ_FIXTURE_LOCK=str(self.lock), DEVQ_FIXTURE_HOST=str(self.host),
                    DEVQ_FIXTURE_LOCK_NAMES="1")

    def inspect(self, *args, cwd=None):
        return json.loads(subprocess.check_output(
            [str(SCRIPT), *args], cwd=cwd or self.root, env=self.environment(), timeout=5))

    def explain(self, args, cwd=None, mode=None):
        return self.inspect("--explain", *([mode] if mode else []), "--", *args, cwd=cwd)

    def tearDown(self):
        for child in self.children:
            if child.poll() is None:
                try:
                    os.killpg(child.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            child.wait(timeout=3)
            if child.stdout:
                child.stdout.close()
            if child.stderr:
                child.stderr.close()

    def launch(self, args, cwd=None, mode=None, heavy=1, adaptive=False):
        self.configure(heavy, adaptive)
        child = subprocess.Popen(
            [str(SCRIPT), *([mode] if mode else []), "--", *args],
            cwd=cwd or self.root, env=self.environment(), stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, start_new_session=True)
        self.children.append(child)
        return child

    def enqueued(self, child):
        # Read just the queue announcement, leaving all later diagnostics intact.
        line = bytearray()
        fd = child.stderr.fileno()
        while not line.endswith(b"\n"):
            self.assertTrue(select.select([fd], [], [], 3)[0], "missing queue announcement")
            byte = os.read(fd, 1)
            self.assertTrue(byte, "launcher exited before queueing")
            line.extend(byte)
        self.assertIn(b"heavy queue", line)

    def ready(self, path):
        deadline = time.monotonic() + 7
        while not path.exists():
            self.assertLess(time.monotonic(), deadline, "fixture never started")
            time.sleep(0.02)

    def blocked_helper(self, code=0, mode=None):
        # --heavy changes admission, not the history key. Use distinct script
        # paths so a real measurement in one case cannot change the next cap.
        helper = self.root/("forced.py" if mode else "inspect.py")
        helper.write_text("import os,sys\nfrom pathlib import Path\n"
                          "print(os.environ['DEV_LIMIT_LANE'],os.environ['DEV_LIMIT_WORKERS'],flush=True)\n"
                          "with open('runs','a') as f: f.write('1')\n"
                          "print('child output',file=sys.stderr)\n"
                          f"sys.exit({code})")
        args = [sys.executable, str(helper)]
        key = profile_key(self.root.resolve(),args,"other")
        self.set_sensor(80)
        child = self.launch(args,self.root,mode=mode,adaptive=2)
        self.enqueued(child)
        return child, key

    def add_runs(self, key, count=3, **changes):
        for i in range(count):
            row = dict(queued_at=time.time()-50+i, profile=key, wait_ms=20000, run_ms=1000,
                       cpu_cores=.5,peak_mib=150,exit_code=0,partial_tree=False,lane="heavy")
            self.log.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with self.log.open("a") as stream:
                print(json.dumps(dict(row, **changes)), file=stream)

    def hold(self, name):
        fd = os.open(self.root / name, os.O_CREAT | os.O_RDWR, 0o600)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fd

    def test_move_behind_gate_notifies_parent_once_and_propagates_failure(self):
        self.hold("dev-limit-admission.lock")
        child,key = self.blocked_helper(code=23)
        self.add_runs(key)
        stdout,stderr = child.communicate(timeout=5)
        self.assertEqual(child.returncode,23,stderr)
        self.assertEqual(stdout.strip(),"light 1")
        self.assertIn("waiting behind",stderr)
        self.assertIn("heavy -> light (history-small)",stderr)
        self.assertIn("child output",stderr)
        self.assertEqual(stderr.count("moved job finished (light), exit=23"),1)
        self.assertEqual((self.root/"runs").read_text(),"1")
        rows=self.records()
        self.assertEqual(len(rows),4)
        row=rows[-1]
        self.assertEqual((row["initial_lane"],row["lane"],row["samples"],row["exit_code"]),("heavy","light",3,23))
        self.assertGreaterEqual(row["wait_ms"],row["moved_ms"])
        self.assertNotIn("inspect.py",json.dumps(row))
        report = self.inspect("--queue-review")
        self.assertEqual((report["moved_24h"],report["moved_failed_24h"]),(1,1))
        self.assertEqual(report["last_24h"]["light"]["count"],0)
        self.hold("dev-limit-light-1.lock")
        self.hold("dev-limit-reserve-light-1")

    def test_move_at_front_respects_memory_and_light_capacity(self):
        self.hold("queue.lock")
        self.hold("dev-limit-heavy-2.lock")
        self.hold("dev-limit-light-1.lock")
        busy = self.hold("dev-limit-light-2.lock")
        child,key = self.blocked_helper()
        self.add_runs(key)
        # Exercise at least one real two-second admission cycle in each state.
        time.sleep(2.25)
        self.assertIsNone(child.poll())
        self.set_sensor(80, available=500)
        fcntl.flock(busy,fcntl.LOCK_UN)
        time.sleep(2.25)
        self.assertIsNone(child.poll())
        self.set_sensor(80)
        stdout,stderr = child.communicate(timeout=4)
        self.assertEqual((child.returncode,stdout.strip()),(0,"light 1"),stderr)
        self.assertIn("exit=0",stderr)
        self.assertEqual(self.records()[-1]["slot"],2)
        self.hold("dev-limit-admission.lock")

    def test_queued_forced_or_unproven_stays_heavy(self):
        gate=self.hold("dev-limit-admission.lock")
        for mode in [None,"--heavy"]:
            child,key=self.blocked_helper(mode=mode)
            # Keep projected CPU below 85% even on a single core. This case
            # exercises queue eligibility at 80%, not the predicted-CPU cap.
            self.add_runs(key, partial_tree=mode is None, cpu_cores=0.02)
            time.sleep(1.2)
            self.assertIsNone(child.poll())
            fcntl.flock(gate,fcntl.LOCK_UN)
            stdout,stderr=child.communicate(timeout=5)
            self.assertEqual(stdout.strip(),"heavy 2",stderr)
            self.assertNotIn("heavy -> light",stderr)
            fcntl.flock(gate,fcntl.LOCK_EX|fcntl.LOCK_NB)

    def test_forced_heavy_honors_cpu_history_from_the_same_command(self):
        helper = self.root/"budget.py"
        helper.write_text("import os; print(os.environ['DEV_LIMIT_LANE'],os.environ['DEV_LIMIT_WORKERS'])")
        args = [sys.executable,str(helper)]
        self.set_sensor(80)
        self.add_runs(profile_key(self.root,args,"other"), count=1,
                      cpu_cores=(os.cpu_count() or 1)*0.1)
        child=self.launch(args,self.root,mode="--heavy",adaptive=2)
        stdout,stderr=child.communicate(timeout=5)
        self.assertEqual(child.returncode,0,stderr)
        self.assertEqual(stdout.strip(),"heavy 1",stderr)
        self.assertIn("decision=predicted-cpu",stderr)

    def test_live_admission_counts_holes_and_inherits_worker_limit(self):
        # Real lock files and independent launchers, with only the sensor readings simulated.
        self.set_sensor(40)
        def launch(key):
            return self.launch([str(SCRIPT), "--", sys.executable, "-c",
                "import os,sys,time;from pathlib import Path;p=Path(sys.argv[1]);"
                "p.write_text(os.environ['DEV_LIMIT_WORKERS']+os.environ['VITEST_MAX_FORKS']);"
                "\nwhile not Path('go'+p.name).exists():time.sleep(.02)", key], self.root, heavy=2, adaptive=True)
        a = launch("a")
        self.ready(self.root / "a")
        b = launch("b")
        self.ready(self.root / "b")
        self.assertEqual((self.root / "a").read_text(), "33")
        c = launch("c")
        self.ready(self.root / "c")
        self.assertEqual((self.root / "c").read_text(), "22")
        self.set_sensor(95)
        (self.root / "goa").touch()
        self.assertEqual(a.wait(timeout=3), 0)
        d = launch("d")
        time.sleep(.45)
        self.assertFalse((self.root / "d").exists())
        (self.root / "gob").touch()
        self.assertEqual(b.wait(timeout=3), 0)
        time.sleep(.25)
        self.assertFalse((self.root / "d").exists())
        (self.root / "goc").touch()
        self.assertEqual(c.wait(timeout=3), 0)
        self.ready(self.root / "d")
        self.assertEqual((self.root / "d").read_text(), "11")
        (self.root / "god").touch()
        self.assertEqual(d.wait(timeout=3), 0)
        rows = self.records()
        self.assertEqual([r["workers"] for r in rows], [3, 3, 2, 1])
        self.assertEqual([r["decision"] for r in rows], ["normal", "normal", "spare", "busy"])

    def test_different_repositories_share_one_queue(self):
        a, b = self.root / "repo-a", self.root / "repo-b"
        a.mkdir(); b.mkdir()
        ready, release, second = self.root / "ready", self.root / "release", self.root / "second"
        first = self.launch([sys.executable, "-c", "from pathlib import Path;import sys,time;r,g=map(Path,sys.argv[1:]);r.touch();\nwhile not g.exists():time.sleep(.01)", str(ready), str(release)], a)
        self.ready(ready)
        other = self.launch([sys.executable, "-c", "from pathlib import Path;import sys;Path(sys.argv[1]).touch()", str(second)], b)
        time.sleep(0.25)
        self.assertIsNone(other.poll())
        self.assertFalse(second.exists())
        release.touch()
        self.assertEqual(first.wait(timeout=3), 0)
        self.assertEqual(other.wait(timeout=3), 0)
        self.assertTrue(second.exists())

    def test_exit_status_and_worker_environment(self):
        child = self.launch([sys.executable, "-c", "import os,json,sys;print(json.dumps([os.getenv(k) for k in ['TURBO_CONCURRENCY','VITEST_MAX_FORKS','VITEST_MAX_THREADS','JEST_MAX_WORKERS']]));sys.exit(23)"])
        stdout, _ = child.communicate(timeout=3)
        self.assertEqual(child.returncode, 23)
        self.assertEqual(json.loads(stdout), ["3"] * 4)

    def test_git_hook_preserves_stdin_argv_and_exit_code(self):
        script = self.root / "pre-push"
        script.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n/bin/cat\nexit 39\n')
        script.chmod(0o700)
        refs = b"refs/heads/main " + b"a" * 40 + b" refs/heads/main " + b"b" * 40 + b"\n"
        run = subprocess.run(
            [SCRIPT, "--git-hook", "--", script, "origin", "path with spaces"],
            cwd=self.root, env=self.environment(), input=refs, capture_output=True, timeout=5,
        )
        self.assertEqual(run.returncode, 39, run.stderr)
        self.assertEqual(run.stdout, b"origin\npath with spaces\n" + refs)
        row, = self.records()
        self.assertEqual((row["lane"], row["exit_code"]), ("heavy", 39))

    def records(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_light_classification_is_narrow(self):
        file = str(self.root / "foo.test.js")
        Path(file).touch()
        for args in [["node", "--test", file], ["pnpm", "exec", "vitest", "run", file],
                     ["jest", "--runTestsByPath", file], ["pytest", file + "::test_x"]]:
            self.assertEqual(self.explain(args)["kind"], "single-test")
        self.assertEqual(self.explain(["eslint", file])["kind"], "single-check")
        for args in [["vitest", "run"], ["jest", file], ["pytest", str(self.root)],
                     ["pnpm", "verify"], ["playwright", "test", file], ["xcodebuild"],
                     ["node", "--test", file, file, file, file], ["bash", "-c", "pnpm test"]]:
            self.assertEqual(self.explain(args)["lane"], "heavy")

    def test_two_light_slots_alongside_one_heavy_and_timing(self):
        def hold(key, mode):
            return self.launch([sys.executable, "-c",
                "from pathlib import Path;import time,sys;Path('ready'+sys.argv[1]).touch();\n"
                "while not Path('go'+sys.argv[1]).exists():time.sleep(.01)", key],
                self.root, mode)
        a = hold("a", "--heavy")
        b = hold("b", "--light")
        c = hold("c", "--light")
        for key in "abc":
            self.ready(self.root / ("ready" + key))
        waiting = hold("d", "--light")
        time.sleep(.3)
        self.assertFalse((self.root / "readyd").exists())
        (self.root / "goc").touch()
        self.ready(self.root / "readyd")
        for key in "abd":
            (self.root / ("go" + key)).touch()
        for p in [a,b,c,waiting]:
            self.assertEqual(p.wait(timeout=3), 0)
        rows = self.records()
        self.assertEqual(sorted(r["lane"] for r in rows), ["heavy","light","light","light"])
        self.assertEqual({r["slot"] for r in rows if r["lane"]=="light"}, {1,2})
        self.assertGreater(max(r["wait_ms"] for r in rows), 100)
        self.assertGreater(max(r["run_ms"] for r in rows), 200)
        self.assertNotIn(str(self.root), json.dumps(rows))
        self.assertNotIn("ready", json.dumps(rows))

    def test_two_heavy_slots_share_the_machine_but_not_ports_or_devices(self):
        def hold(key, *extra, mode=None):
            return self.launch([sys.executable, "-c",
                "from pathlib import Path;import time,sys;Path('ready'+sys.argv[1]).touch();\n"
                "while not Path('go'+sys.argv[1]).exists():time.sleep(.01)", key, *extra],
                self.root, mode, heavy=2)
        def started(key):
            return (self.root / ("ready" + key)).exists()
        def go(key):
            (self.root / ("go" + key)).touch()
        jobs = [hold("a", "scripts/e2e-local.sh")]
        self.ready(self.root / "readya")
        jobs += [hold("b", "pnpm test:e2e"), hold("c", mode="--heavy")]
        time.sleep(.6)
        self.assertFalse(started("b") or started("c"))
        # The jobs waiting for the shared lock hold no slot, so an ordinary one takes the second.
        jobs.append(hold("d"))
        self.ready(self.root / "readyd")
        jobs.append(hold("e"))
        time.sleep(.6)
        self.assertFalse(started("e"))
        for key in "abcde":
            go(key)
        for job in jobs:
            self.assertEqual(job.wait(timeout=5), 0)
        self.assertEqual({r["slot"] for r in self.records()}, {1, 2})

    def worktree(self, name, own_ports=True):
        root = self.root / name
        (root / "app").mkdir(parents=True)
        (root / ".git").touch()
        if own_ports:
            folder = self.config.parent / "plugins.d"
            folder.mkdir(exist_ok=True)
            atomic_json(folder / "ports.json", dict(
                version=1, name="ports", rules=[dict(marker=".devq/isolated-ports", isolated_ports=True)]))
            (root / ".devq").mkdir()
            (root / ".devq/isolated-ports").touch()
        return root

    def locks(self, args, cwd, mode=None):
        return self.explain(args, cwd, mode)["fixture_locks"]

    def test_only_jobs_that_share_ports_or_a_device_take_a_lock(self):
        for args, mode in [(["bash", "scripts/e2e/run.sh"], None), (["git", "push"], None),
                           (["pre-push"], "--heavy"), (["pytest", "tests/test_db.py"], "--heavy"),
                           (["bash", "-lc", "pnpm drive:web"], None)]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, self.root, mode), ["dev-limit-shared.lock"])
        for args, mode in [(["pnpm", "verify"], None), (["/x/source/pre-commit"], "--heavy"),
                           (["vitest", "run"], None)]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, self.worktree("w" + args[0].replace("/", "")), mode), [])

    def test_a_worktree_with_its_own_ports_shares_them_with_no_other(self):
        a, b, old = self.worktree("a"), self.worktree("b"), self.worktree("old", own_ports=False)
        for args, mode in [(["bash", "scripts/push-gate.sh"], None), (["git", "push", "-u", "origin", "x"], None),
                           (["/x/source/pre-push"], "--heavy"), (["pnpm", "test:e2e", "account.spec.ts"], None),
                           (["bash", "-lc", "cd app && pnpm test:accept"], None),
                           (["bash", "scripts/prepush.sh"], None)]:
            with self.subTest(args=args):
                own = self.locks(args, a, mode)
                self.assertEqual(len(own), 1)
                self.assertNotEqual(own, ["dev-limit-shared.lock"])
                self.assertEqual(own, self.locks(args, a / "app", mode))
                self.assertNotEqual(own, self.locks(args, b, mode))
                self.assertEqual(self.locks(args, old, mode), ["dev-limit-shared.lock"])

    def test_a_phone_a_direct_playwright_and_an_explicit_heavy_job_stay_alone_on_the_machine(self):
        a = self.worktree("a")
        gate = self.locks(["bash", "scripts/push-gate.sh"], a)
        for args, mode in [(["bash", "scripts/e2e/run.sh"], None), (["pnpm", "e2e:local", "web"], None),
                           (["pnpm", "exec", "playwright", "test"], None), (["agent-device", "open"], None),
                           (["bash", "-lc", "pnpm test:e2e && xcrun simctl list"], None),
                           (["pytest", "tests/test_db.py"], "--heavy")]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, a, mode), [*gate, "dev-limit-shared.lock"])

    def test_the_worktree_is_the_one_the_command_goes_to(self):
        a, b = self.worktree("a"), self.worktree("b")
        there = self.locks(["pnpm", "test:e2e"], b)
        for command in [f"cd {b}/app && pnpm test:e2e", f"pnpm -C {b}/app test:e2e", "cd ../b && pnpm test:e2e"]:
            with self.subTest(command=command):
                self.assertEqual(self.locks(["bash", "-lc", command], a), there)
        for command in ["cd $W && pnpm test:e2e", f"cd {b} && pnpm test:e2e; cd {a} && pnpm test:e2e"]:
            with self.subTest(command=command):
                self.assertIn("dev-limit-shared.lock", self.locks(["bash", "-lc", command], a))

    def test_two_worktrees_run_the_gate_at_once_and_one_worktree_does_not(self):
        a, b = self.worktree("a"), self.worktree("b")
        def gate(key, cwd):
            return self.launch([sys.executable, "-c",
                "from pathlib import Path;import time,sys;r=Path(sys.argv[1]);r.with_name('ready'+r.name).touch();\n"
                "while not r.with_name('go'+r.name).exists():time.sleep(.01)", str(self.root / key), "push-gate"], cwd, heavy=3)
        jobs = [gate("x", a), gate("y", b)]
        self.ready(self.root / "readyx")
        self.ready(self.root / "readyy")
        jobs.append(gate("z", a / "app"))
        time.sleep(.6)
        self.assertFalse((self.root / "readyz").exists())
        for key in "xyz":
            (self.root / ("go" + key)).touch()
        for job in jobs:
            self.assertEqual(job.wait(timeout=5), 0)

    def test_old_lockf_blocks_heavy_but_not_auto_light(self):
        marker = self.root / "native"
        holder = subprocess.Popen(["/usr/bin/lockf","-k",str(self.root/"queue.lock"),
            sys.executable, "-c", "import time,pathlib;pathlib.Path('native').touch();time.sleep(30)"],
            cwd=self.root, start_new_session=True)
        self.children.append(holder)
        self.ready(marker)
        file = self.root / "check.py"
        file.write_text("x = 1")
        heavy = self.launch([sys.executable, "-m", "py_compile", str(file)], mode="--heavy")
        light = self.launch([sys.executable, "-m", "py_compile", str(file)])
        self.assertEqual(light.wait(timeout=3), 0)
        self.assertIsNone(heavy.poll())
        heavy.terminate()
        self.assertEqual(heavy.wait(timeout=3), 143)
        done, cancelled = self.records()
        self.assertEqual(done["lane"], "light")
        self.assertIsNone(cancelled["run_ms"])
        self.assertEqual(cancelled["signal"], 15)

    def test_nested_inherits_and_only_outer_is_timed(self):
        p = self.launch([str(SCRIPT), "--heavy", "--", sys.executable, "-c",
                         "import os;print(os.environ['DEV_LIMIT_LANE'])"], mode="--light")
        self.assertEqual(p.communicate(timeout=3)[0].strip(), "light")
        self.assertEqual(len(self.records()), 1)

    def test_explicit_light_cannot_demote_a_known_heavy_job(self):
        p = self.launch(["bash", "-c", "echo $DEV_LIMIT_LANE; false && pnpm verify"], mode="--light")
        self.assertEqual(p.communicate(timeout=3)[0].strip(), "heavy")
        self.assertEqual(self.records()[0]["exit_code"], 1)

    def test_direct_termination_forwards_and_records_signal(self):
        ready = self.root / "start"
        p = self.launch([sys.executable, "-c",
                         "import time,sys,pathlib;pathlib.Path(sys.argv[1]).touch();time.sleep(30)",
                         str(ready)], mode="--light")
        self.ready(ready)
        p.terminate()
        self.assertEqual(p.wait(timeout=3), 143)
        row, = self.records()
        self.assertEqual(row["signal"], 15)
        self.assertIsNotNone(row["run_ms"])

    def test_log_falls_back_to_a_private_file(self):
        # A non-directory at .local forbids writes to the preferred log.
        (self.home / ".local").touch()
        log = self.root / "dev-limit-timings.jsonl"
        child = self.launch([sys.executable, "-c", "pass"])
        self.assertEqual(child.wait(timeout=3), 0)
        row = json.loads(log.read_text())
        self.assertEqual((row["lane"], row["exit_code"]), ("heavy", 0))
        self.assertFalse(self.log.exists())
        self.assertEqual(log.stat().st_mode & 0o777, 0o600)

    def test_empty_command_fails_without_running_anything(self):
        # devq with no arguments is status. The legacy entry still requires a command.
        legacy = self.root / "dev-limit"
        legacy.symlink_to(SCRIPT)
        result = subprocess.run([str(legacy)], capture_output=True, text=True, cwd=self.root,
                                env=self.environment(), timeout=3)
        self.assertFalse(self.log.exists())
        self.assertEqual(result.returncode, 64)

    def test_interruption_releases_the_queue(self):
        ready = self.root / "ready"
        first = self.launch([sys.executable, "-c", "from pathlib import Path;import sys,time;Path(sys.argv[1]).touch();time.sleep(30)", str(ready)])
        self.ready(ready)
        os.killpg(first.pid, signal.SIGTERM)
        first.wait(timeout=3)
        self.assertEqual(self.launch([sys.executable, "-c", "pass"]).wait(timeout=3), 0)


if __name__ == "__main__":
    unittest.main()
