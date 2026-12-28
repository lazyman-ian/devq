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
        self.set_sensor(20)
        self.configure()
        # Stop before launching anything if this is a release binary.
        policy = self.inspect("--show-policy")
        self.assertEqual(policy["lock_file"], str(self.lock), "requires --features fixtures")
        self.assertEqual(policy["timing_logs"][0], str(self.log))

    def configure(self):
        atomic_json(self.config, dict(workers=3))

    def set_sensor(self, cpu, available=32000):
        atomic_json(self.host, dict(cores=12,ram_mib=32768,available_mib=available, swapouts=0, memory="normal",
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

    def launch(self, args, cwd=None, mode=None):
        child = subprocess.Popen(
            [str(SCRIPT), *([mode] if mode else []), "--", *args],
            cwd=cwd or self.root, env=self.environment(), stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, start_new_session=True)
        self.children.append(child)
        return child

    def ready(self, path):
        deadline = time.monotonic() + 7
        while not path.exists():
            self.assertLess(time.monotonic(), deadline, "fixture never started")
            time.sleep(0.02)

    def add_runs(self, key, count=3, **changes):
        for i in range(count):
            row = dict(queued_at=time.time()-50+i, profile=key, wait_ms=20000, run_ms=1000,
                       cpu_cores=.5,peak_mib=150,exit_code=0,partial_tree=False,lane="pool")
            self.log.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with self.log.open("a") as stream:
                print(json.dumps(dict(row, **changes)), file=stream)

    def hold(self, name):
        fd = os.open(self.root / name, os.O_CREAT | os.O_RDWR, 0o600)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fd

    def test_exclusive_honors_cpu_history_from_the_same_command(self):
        helper = self.root/"budget.py"
        helper.write_text("import os; print(os.environ['DEV_LIMIT_LANE'],os.environ['DEV_LIMIT_WORKERS'])")
        args = [sys.executable,str(helper)]
        self.set_sensor(80)
        self.add_runs(profile_key(self.root,args,"other"), count=1,
                      cpu_cores=2.1)
        child=self.launch(args,self.root,mode="--exclusive")
        stdout,stderr=child.communicate(timeout=5)
        self.assertEqual(child.returncode,0,stderr)
        self.assertEqual(stdout.strip(),"pool 1",stderr)
        self.assertIn("decision=predicted-cpu",stderr)

    def test_live_admission_counts_holes_and_inherits_worker_limit(self):
        # Real lock files and independent launchers, with only the sensor readings simulated.
        self.set_sensor(15)
        def launch(key):
            return self.launch([str(SCRIPT), "--", sys.executable, "-c",
                "import os,sys,time;from pathlib import Path;p=Path(sys.argv[1]);"
                "p.write_text(os.environ['DEV_LIMIT_WORKERS']+os.environ['VITEST_MAX_FORKS']);"
                "\nwhile not Path('go'+p.name).exists():time.sleep(.02)", key], self.root)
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
        self.set_sensor(75)
        (self.root / "goc").touch()
        self.assertEqual(c.wait(timeout=3), 0)
        self.ready(self.root / "d")
        self.assertEqual((self.root / "d").read_text(), "11")
        (self.root / "god").touch()
        self.assertEqual(d.wait(timeout=3), 0)
        rows = self.records()
        self.assertEqual([r["workers"] for r in rows], [3, 3, 2, 1])
        self.assertEqual([r["decision"] for r in rows], ["balanced", "balanced", "balanced", "warm"])

    def test_different_repositories_share_one_queue(self):
        self.set_sensor(0, available=6144)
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
        self.assertEqual((row["lane"], row["exit_code"]), ("pool", 39))

    def records(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_resource_waiters_do_not_claim_memory(self):
        self.set_sensor(0, available=8192)
        def hold(key, *extra, mode=None):
            return self.launch([sys.executable, "-c",
                "from pathlib import Path;import time,sys;Path('ready'+sys.argv[1]).touch();\n"
                "while not Path('go'+sys.argv[1]).exists():time.sleep(.01)", key, *extra],
                self.root, mode)
        def started(key):
            return (self.root / ("ready" + key)).exists()
        def go(key):
            (self.root / ("go" + key)).touch()
        jobs = [hold("a", "scripts/e2e-local.sh")]
        self.ready(self.root / "readya")
        jobs += [hold("b", "pnpm test:e2e"), hold("c", mode="--exclusive")]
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
                           (["pre-push"], "--exclusive"), (["pytest", "tests/test_db.py"], "--exclusive"),
                           (["bash", "-lc", "pnpm drive:web"], None)]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, self.root, mode), ["dev-limit-shared.lock"])
        for args, mode in [(["pnpm", "verify"], None), (["/x/source/pre-commit"], "--exclusive"),
                           (["vitest", "run"], None)]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, self.worktree("w" + args[0].replace("/", "")), mode), [])

    def test_a_worktree_with_its_own_ports_shares_them_with_no_other(self):
        a, b, old = self.worktree("目录"), self.worktree("b"), self.worktree("old", own_ports=False)
        legacy_key = hashlib.sha256(os.fsencode(a)).hexdigest()[:16]
        for args, mode in [(["bash", "scripts/push-gate.sh"], None), (["git", "push", "-u", "origin", "x"], None),
                           (["/x/source/pre-push"], "--exclusive"), (["pnpm", "test:e2e", "account.spec.ts"], None),
                           (["bash", "-lc", "cd app && pnpm test:accept"], None),
                           (["bash", "scripts/prepush.sh"], None)]:
            with self.subTest(args=args):
                own = self.locks(args, a, mode)
                self.assertEqual(own, [f"dev-limit-worktree-{legacy_key}.lock"])
                self.assertEqual(own, self.locks(args, a / "app", mode))
                self.assertNotEqual(own, self.locks(args, b, mode))
                self.assertEqual(self.locks(args, old, mode), ["dev-limit-shared.lock"])

    def test_a_phone_a_direct_playwright_and_an_exclusive_job_stay_alone_on_the_machine(self):
        a = self.worktree("a")
        gate = self.locks(["bash", "scripts/push-gate.sh"], a)
        for args, mode in [(["bash", "scripts/e2e/run.sh"], None), (["pnpm", "e2e:local", "web"], None),
                           (["pnpm", "exec", "playwright", "test"], None), (["agent-device", "open"], None),
                           (["bash", "-lc", "pnpm test:e2e && xcrun simctl list"], None),
                           (["pytest", "tests/test_db.py"], "--exclusive")]:
            with self.subTest(args=args):
                self.assertEqual(self.locks(args, a, mode), [*gate, "dev-limit-shared.lock"])

    def test_playwright_never_raises_project_concurrency_or_loads_config_itself(self):
        atomic_json(self.config, dict(workers=3, adaptive=dict(history=dict(enabled=False))))
        tool = self.root / "playwright"
        tool.write_text(f"#!{sys.executable}\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n")
        tool.chmod(0o700)
        def delivered(*args):
            job = self.launch([str(tool), "test", *args])
            out, err = job.communicate(timeout=5)
            self.assertEqual(job.returncode, 0, err)
            return json.loads(out)
        self.assertIn(f"--workers={min(3, max(1, os.cpu_count() // 2))}", delivered())
        for ext in ("ts", "cjs", "mjs", "js", "cts", "mts"):
            config = self.root / f"playwright.config.{ext}"
            config.write_text("require('fs').writeFileSync('loaded','yes')\nmodule.exports={workers:1}\n")
            with self.subTest(ext=ext):
                self.assertEqual(delivered("foo", "--", "bar"), ["test", "foo", "--workers=1", "--", "bar"])
                self.assertFalse((self.root / "loaded").exists())
            config.unlink()

    def test_browser_sharing_requires_isolation_and_preserves_machine_exclusion(self):
        a,b = self.worktree("browser-a"),self.worktree("browser-b")
        tool = self.root / "playwright"
        tool.write_text(f'#!{sys.executable}\nimport sys,time\nfrom pathlib import Path\n'
                        'p=Path(sys.argv[2]);p.touch()\nwhile not p.with_suffix(".go").exists():time.sleep(.02)\n')
        tool.chmod(0o700)
        for cwd in (a,b):
            (cwd / ".devq").mkdir(exist_ok=True)
            (cwd / ".devq/isolated-browser").touch()
        args = [str(tool), "test"]
        environment = self.environment
        self.environment = lambda: {k:v for k,v in environment().items()
                                    if not k.endswith(("_PORT","_CDP_ENDPOINT")) and k not in
                                    ("GITHUB_ACTIONS","PORT","PW_TEST_CONNECT_WS_ENDPOINT",
                                     "PWDEBUG","PLAYWRIGHT_WS_ENDPOINT","BROWSER_WS_ENDPOINT")}
        self.assertEqual(self.explain(args,a)["locks"], ["worktree","browser-shared"])
        for extra in ("--ui","--debug","--config=elsewhere","--output=/tmp/test"):
            self.assertEqual(self.explain(args+[extra],a)["locks"], ["worktree","machine"])
        x=self.launch(args+["first"],a)
        y=self.launch(args+["other"],b)
        self.ready(a/"first")
        self.ready(b/"other")
        self.assertTrue(self.inspect("--status","--json")["machine_shared"])
        z=self.launch(args+["same"],a)
        exclusive=self.launch(args+["exclusive"],self.root,"--exclusive")
        time.sleep(.18)
        self.assertFalse((a/"same").exists() or (self.root/"exclusive").exists())
        for cwd,name,child in ((a,"first",x),(b,"other",y),(a,"same",z),(self.root,"exclusive",exclusive)):
            (cwd/(name+".go")).touch()
        for child in (x,y,z,exclusive):
            self.assertEqual(child.wait(timeout=6),0)
        plugin=self.home/".config/devq/plugins.d/ports.json"
        plugin.parent.mkdir(parents=True, exist_ok=True)
        atomic_json(plugin,dict(version=1,name="ports",rules=[dict(marker="ports.mjs",isolated_ports=True)]))
        (a/"ports.mjs").touch()
        (a/".devq/isolated-browser").unlink()
        wrapped=["node","../ports.mjs","--","playwright","test"]
        self.assertEqual(self.explain(wrapped,a/"app")["locks"],["worktree","browser-shared"])
        self.assertEqual(self.explain(wrapped,a/"app","--exclusive")["locks"],["worktree","machine"])
        self.assertEqual(self.explain(["node","other.mjs",*wrapped[2:]],a)["locks"],["worktree","machine"])
        self.environment = lambda: dict(environment(), E2E_WEB_PORT="3100")
        self.assertEqual(self.explain(wrapped,a/"app")["locks"],["worktree","machine"])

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
                "while not r.with_name('go'+r.name).exists():time.sleep(.01)", str(self.root / key), "push-gate"], cwd)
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

    def test_nested_inherits_and_only_outer_is_timed(self):
        p = self.launch([str(SCRIPT), "--exclusive", "--", sys.executable, "-c",
                         "import os;print(os.environ['DEV_LIMIT_LANE'])"], mode="--single")
        self.assertEqual(p.communicate(timeout=3)[0].strip(), "pool")
        self.assertEqual(len(self.records()), 1)

    def test_direct_termination_forwards_and_records_signal(self):
        ready = self.root / "start"
        p = self.launch([sys.executable, "-c",
                         "import time,sys,pathlib;pathlib.Path(sys.argv[1]).touch();time.sleep(30)",
                         str(ready)], mode="--single")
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
        self.assertEqual((row["lane"], row["exit_code"]), ("pool", 0))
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
