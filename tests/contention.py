"""Run with python3 -B tests/contention.py /path/to/devq-fixture [-v].

Exercise real competing processes and release notifications. All commands,
locks, history, user configuration and sensor data belong to a private fixture.
"""
import fcntl
import json
import os
import select
import signal
import subprocess
import sys
import time
import unittest
from pathlib import Path

import queue_compat as queue


@unittest.skipUnless(sys.platform == "darwin", "native macOS queue")
class Contention(unittest.TestCase):
    # Reuse the isolated HOME, --features fixtures check and process cleanup
    # without inheriting the complete lifecycle test suite.
    tearDown = queue.QueueTests.tearDown
    inspect = queue.QueueTests.inspect
    explain = queue.QueueTests.explain
    launch = queue.QueueTests.launch
    ready = queue.QueueTests.ready
    hold = queue.QueueTests.hold
    records = queue.QueueTests.records
    add_runs = queue.QueueTests.add_runs
    def configure(self):
        queue.atomic_json(self.config, {})

    def set_sensor(self, cpu, **changes):
        values = dict(cores=12, ram_mib=32768, available_mib=30000,
                      cpu_pct=cpu, memory="normal", thermal="nominal", swapouts=0)
        queue.atomic_json(self.host, dict(values, **changes))

    def environment(self):
        env = queue.QueueTests.environment(self)
        env["PATH"] = str(self.root)
        return env

    def setUp(self):
        queue.QueueTests.setUp(self)
        self.set_sensor(2)
        for name in ("go", "pytest"):
            stub = self.root / name
            stub.write_text('#!/bin/sh\n'
                            'echo "$DEV_LIMIT_LANE $DEV_LIMIT_WORKERS $*"\n')
            stub.chmod(0o700)
        (self.root / "test_local.py").touch()
        (self.root / "hold.py").write_text(
            "import sys,time\nfrom pathlib import Path\n"
            "tag=sys.argv[1]\nPath(tag).touch()\n"
            "while not Path(tag+'.go').exists(): time.sleep(.005)\n")

    def holder(self, tag):
        child = self.launch([sys.executable, "hold.py", tag])
        self.ready(self.root / tag)
        return child, tag

    def release(self, holder):
        child, tag = holder
        (self.root / (tag + ".go")).touch()
        _, err = child.communicate(timeout=3)
        self.assertEqual(child.returncode, 0, err)

    def until(self, child, text, timeout=3):
        deadline = time.monotonic() + timeout
        data = bytearray()
        fd = child.stderr.fileno()
        while text.encode() not in data:
            timeout = max(0, deadline - time.monotonic())
            self.assertTrue(select.select([fd], [], [], timeout)[0], (text, data))
            chunk = os.read(fd, 4096)
            self.assertTrue(chunk, (text, data))
            data.extend(chunk)

    def waiting_snapshot(self):
        # Status is nonblocking. A concurrent admission can make the snapshot
        # unavailable. Never retry a real count or a different queue order.
        deadline = time.monotonic() + 2
        while True:
            waiting = self.inspect("--status", "--json")["waiting"]
            if waiting is not None:
                return waiting
            self.assertLess(time.monotonic(), deadline, "waiting snapshot stayed unavailable")
            time.sleep(.02)

    def cancel(self, child):
        child.send_signal(signal.SIGTERM)
        out, err = child.communicate(timeout=1)
        self.assertEqual((child.returncode, out), (143, ""), err)
        row = self.records()[-1]
        self.assertEqual((row["signal"], row["slot"], row["run_ms"]), (15, None, None))

    def finished(self, child, timeout=1.15):
        # Leave room for scheduler jitter, but fail before the old 2s poll.
        out, err = child.communicate(timeout=timeout)
        self.assertEqual(child.returncode, 0, err)
        return out.strip(), self.records()[-1]

    def deadline_job(self, *options, command=("/usr/bin/touch", "unexpected")):
        child = subprocess.Popen(
            [queue.SCRIPT, *options, "--", *command], cwd=self.root,
            env=self.environment(), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, start_new_session=True)
        self.children.append(child)
        return child

    def assert_expired(self, child, limit=250):
        out, err = child.communicate(timeout=2)
        self.assertEqual((child.returncode, out), (124, ""), err)
        self.assertIn("queue timeout", err)
        self.assertIn("not started", err)
        self.assertFalse((self.root / "unexpected").exists())
        row = self.records()[-1]
        self.assertEqual((row["queue_timeout"], row["slot"], row["run_ms"]), (True, None, None))
        self.assertIsNone(row.get("queue_signal"))
        self.assertEqual(row["max_wait_ms"], limit)
        self.assertGreaterEqual(row["wait_ms"], limit)
        return err, row

    def test_max_wait_locks(self):
        for name, notice in (("dev-limit-shared.lock", "waiting for machine lock"),
                             ("dev-limit-memory.lock", "waiting for memory lock"),
                             ("dev-limit-admission.lock", "waiting behind another admission")):
            with self.subTest(lock=name):
                fd = self.hold(name)
                child = self.deadline_job("--exclusive", "--max-wait", "250ms")
                err, _ = self.assert_expired(child)
                self.assertIn(notice, err)
                self.assertRegex(err, r"waited=\d+ms")
                fcntl.flock(fd, fcntl.LOCK_UN)
                self.finished(self.launch(["go", "build"], mode="--exclusive"))
                self.assertFalse((self.root / "unexpected").exists())

    def test_max_wait_busy(self):
        self.set_sensor(95, available_mib=None)
        err, row = self.assert_expired(self.deadline_job("--max-wait=250ms", "--single"))
        self.assertIn("waiting (busy)", err)
        self.assertRegex(err, r"waited=\d+ms")
        self.assertIn("need / room", err)
        self.assertRegex(err, r"2048\s*/\s*\?")
        self.assertGreater(row["pressure_ms"], 0)
        # A short deadline must wake the waiter before the usual 1.75s recheck.
        self.assertLess(row["wait_ms"], 1500)
        self.assertEqual(self.waiting_snapshot()["count"], 0)
        self.set_sensor(2)
        self.finished(self.launch(["go", "build"]))
        self.assertFalse((self.root / "unexpected").exists())

    def test_max_wait_spans_machine_lock_and_memory(self):
        self.set_sensor(2, available_mib=4200)
        fd = self.hold("dev-limit-shared.lock")
        job = self.deadline_job("--exclusive", "--max-wait=800ms")
        self.until(job, "waiting for machine lock")
        time.sleep(.35)
        fcntl.flock(fd, fcntl.LOCK_UN)
        err, row = self.assert_expired(job, limit=800)
        self.assertIn("waiting (memory-wait)", err)
        self.assertEqual(row["lock_wait_ms"]["machine"], row["exclusive_ms"])
        self.assertGreater(row["memory_ms"], 0)
        # A fresh deadline on entry to the pool would add a full lock wait.
        self.assertLess(row["wait_ms"] - row["max_wait_ms"], .75 * row["exclusive_ms"])
        recent = self.inspect("--status", "--json")["recent_hour"]
        daily = self.inspect("--queue-review")["last_24h"]
        self.assertEqual(recent["waits"], daily["waits"])
        self.assertEqual(recent["unstarted_reasons"]["timeout"], 1)
        parts = recent["waits"]["unstarted"]
        self.assertEqual(parts["lock_ms"], row["exclusive_ms"])
        self.assertGreater(parts["memory_ms"], 0)
        self.assertEqual(sum(ms for key, ms in parts.items()
                             if key.endswith("_ms") and key != "swap_ms"), row["wait_ms"])

    def test_max_wait_signal(self):
        self.set_sensor(95)
        job = self.launch(["/usr/bin/touch", "unexpected"], mode="--max-wait=1s")
        self.until(job, "waiting (busy)")
        self.cancel(job)
        row = self.records()[-1]
        self.assertEqual(row["queue_signal"], signal.SIGTERM)
        self.assertFalse(row.get("queue_timeout"))
        self.assertEqual(self.waiting_snapshot()["count"], 0)
        self.assertFalse((self.root / "unexpected").exists())

    def test_expired_waiter_loses_priority_even_when_gate_prevents_cleanup(self):
        self.set_sensor(95)
        child = self.deadline_job("--max-wait=500ms", "--exclusive")
        self.until(child, "waiting (busy)")
        self.assertEqual(self.waiting_snapshot()["count"], 1)
        # Prevent best-effort removal at expiry. The next reader must
        # discard the stale entry without waiting for the normal TTL.
        gate = os.open(self.root / "dev-limit-admission.lock", os.O_RDWR)
        try:
            fcntl.flock(gate, fcntl.LOCK_EX)
            self.assert_expired(child, limit=500)
        finally:
            os.close(gate)
        self.assertEqual(self.waiting_snapshot()["count"], 0)
        self.set_sensor(2)
        self.finished(self.launch(["go", "build"], mode="--exclusive"))
        self.assertFalse((self.root / "unexpected").exists())

    def test_max_wait_running_child(self):
        # A child can outlive the queue deadline and itself exit with 124.
        command = ["/bin/sh", "-c", '/bin/sleep .4; echo "$DEV_LIMIT_WORKERS"; exit 124']
        job = self.deadline_job("--max-wait", "250ms", "--single", command=command)
        out, err = job.communicate(timeout=3)
        self.assertEqual((job.returncode, out), (124, "1\n"), err)
        self.assertNotIn("queue timeout", err)
        row = self.records()[-1]
        self.assertFalse(row.get("queue_timeout"))
        self.assertGreater(row["run_ms"], 250)

    def test_max_wait_late_unlock(self):
        # The resource is ready on the first retry after the deadline. A
        # successful lock acquisition must not override an expired wait.
        fd = self.hold("dev-limit-shared.lock")
        job = self.deadline_job("--max-wait=250ms", "--exclusive")
        self.until(job, "waiting for machine lock")
        job.send_signal(signal.SIGSTOP)
        try:
            time.sleep(.3)
            fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            job.send_signal(signal.SIGCONT)
        self.assert_expired(job)
        self.finished(self.launch(["go", "build"], mode="--exclusive"))

    def test_mobile_groups_share_capacity_but_respect_machine_exclusion(self):
        for tool in ("simctl", "devicectl", "adb"):
            stub = self.root / tool
            stub.write_text(f'#!{sys.executable}\nimport sys, time\nfrom pathlib import Path\n'
                            'tag = sys.argv[-1]\nPath(tag).touch()\n'
                            'while not Path(tag + ".go").exists(): time.sleep(.005)\n')
            stub.chmod(0o700)
        sim = self.launch(["simctl", "boot", "first"])
        self.ready(self.root / "first")
        second = self.launch(["simctl", "boot", "second"])
        self.until(second, "waiting for ios-simulator lock")
        phone = self.launch(["devicectl", "device", "install", "app", "-d", "Example", "phone"])
        self.ready(self.root / "phone")
        state = self.inspect("--status", "--json")
        self.assertEqual(state["mobile_locks"], {"ios-simulator": True, "ios-device": True,
                                                  "android-device": False})
        self.cancel(second)
        self.assertFalse((self.root / "second").exists())
        self.release((phone, "phone"))
        machine = self.launch(["adb", "install", "all"], mode="--exclusive")
        self.until(machine, "waiting for machine lock")
        self.assertEqual(self.inspect("--status", "--json")["pool"]["busy"], 1)
        self.release((sim, "first"))
        self.ready(self.root / "all")
        android = self.launch(["adb", "-s", "serial", "install", "android"])
        self.until(android, "waiting for machine lock")
        self.release((machine, "all"))
        self.ready(self.root / "android")
        self.release((android, "android"))
        self.assertFalse(any(self.inspect("--status", "--json")["mobile_locks"].values()))

    def test_debug_stream_skips_slots_and_history_but_dump_uses_pool(self):
        stub = self.root / "adb"
        stub.write_text('#!/bin/sh\necho "${DEV_LIMIT_LANE:-direct} $*"\nexit 17\n')
        stub.chmod(0o700)
        self.hold("dev-limit-shared.lock")
        args = ["adb", "-s", "example-serial", "logcat"]
        self.assertEqual(self.explain(args)["lane"], "direct")
        self.assertEqual(self.explain(args, mode="--exclusive")["locks"], ["machine"])
        stream = self.launch(args)
        self.assertEqual(stream.communicate(timeout=2), ("direct -s example-serial logcat\n", ""))
        self.assertEqual(stream.returncode, 17)
        self.assertFalse(self.log.exists())
        dump = self.launch([*args, "-d"])
        self.assertEqual(dump.communicate(timeout=2)[0], "pool -s example-serial logcat -d\n")
        self.assertEqual(dump.returncode, 17)
        self.assertNotIn("example-serial", self.log.read_text())

    def test_cancel_behind_gate_releases_waiter_and_exclusive_lock(self):
        gate = self.hold("dev-limit-admission.lock")
        for mode in (None, "--exclusive"):
            child = self.launch([sys.executable, "hold.py", "never"], mode=mode)
            self.until(child, "waiting behind")
            self.cancel(child)
            self.assertFalse((self.root / "never").exists())
        successor = self.launch(["go", "build", "./next"], mode="--exclusive")
        self.until(successor, "waiting behind")
        fcntl.flock(gate, fcntl.LOCK_UN)
        _, row = self.finished(successor)
        self.assertEqual((row["lane"], row["slot"]), ("pool", 1))
        self.hold("dev-limit-admission.lock")
        self.hold("dev-limit-shared.lock")

    def test_same_pool_on_different_macs(self):
        queue.atomic_json(self.host, {"cpu_pct": 10})
        self.assertGreater(self.inspect("--show-policy")["adaptive"]["cores"], 0)
        for cores, ram, workers, reserve, cold in [
            (1, 4096, 1, 512, 512), (2, 8192, 1, 1024, 512),
            (3, 8192, 2, 1024, 512), (4, 8192, 3, 1024, 512),
            (12, 32768, 10, 4096, 2048), (18, 131072, 15, 8192, 4096)
        ]:
            self.set_sensor(2, cores=cores, ram_mib=ram)
            for args in (["go", "build"], ["pytest", "test_local.py"], ["adb", "devices"]):
                info = self.explain(args)
                self.assertEqual((info["lane"], info["worker_ceiling"], info["reserve_mib"],
                                  info["request_mib"]), ("pool", workers, reserve, cold))
                self.assertEqual(info["locks"], [])
                self.assertNotIn("may_borrow", info)
        self.assertEqual(self.explain(["adb", "devices"], mode="--exclusive")["locks"], ["machine"])
        self.assertEqual(self.explain(["go", "build"], mode="--single")["worker_ceiling"], 1)

    def test_single_job_tracks_live_cpu_memory_and_recovery(self):
        args = ["go", "build"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, workers=3, cpu_cores=2.9)
        for cpu, available, expected in [(5, 120000, 12), (55, 120000, 5),
                                         (5, 45000, 4), (80, 120000, 1),
                                         (5, 120000, 12)]:
            self.set_sensor(cpu, cores=18, ram_mib=131072, available_mib=available)
            out, row = self.finished(self.launch(args))
            self.assertEqual(out, f"pool {expected} build -p={expected}")
            self.assertEqual(row["workers"], expected)
        queue.atomic_json(self.config, {"workers": 2})
        self.assertEqual(self.finished(self.launch(args))[0], "pool 2 build -p=2")

    def test_all_physical_slots_busy_with_fractional_claims(self):
        self.set_sensor(0, cores=4)
        (self.root/"dev-limit-admission.lock").touch()
        slots = []
        for i in range(4):
            name = f"dev-limit-pool-{i+1}.lock"
            stamp = time.monotonic() - 10
            header = json.dumps([1, 128, stamp]).ljust(64)
            (self.root/name).write_text(header + json.dumps([stamp, 1]))
            slots.append(self.hold(name))
        state = self.inspect("--status", "--json")
        self.assertEqual(state["pool"]["reserved_cores"], 1)
        job = self.launch(["go", "build"])
        self.until(job, "waiting (slots)")
        self.cancel(job)
        cancelled = self.records()[-1]
        self.assertEqual(cancelled["decision"], "cpu-wait")
        self.assertGreater(cancelled["blocked"]["slots"], 0)
        job = self.launch(["go", "build"])
        self.until(job, "waiting (slots)")
        fcntl.flock(slots[0], fcntl.LOCK_UN)
        (self.root/"dev-limit-pool-1.lock").touch()
        _, row = self.finished(job, timeout=4)
        self.assertEqual(row["reserved_cores"], .75)
        self.assertEqual(row["workers"], 2)

    def test_cpu_reservations_and_release(self):
        self.set_sensor(0)
        holders = [self.holder(str(i)) for i in range(2)]
        status = self.inspect("--status", "--json")
        self.assertEqual(status["pool"]["busy"], 2)
        self.assertEqual(status["pool"]["reserved_cores"], 10)
        self.assertEqual(status["reserved_mib"], 4096)
        self.assertEqual(status["room_mib"], 21808)
        for name in ("heavy", "light"):
            self.assertNotIn(name, status)
        job = self.launch(["pytest", "test_local.py"])
        self.until(job, "cpu-wait")
        self.release(holders[0])
        out, row = self.finished(job)
        self.assertEqual(out, "pool 7 test_local.py")
        self.assertEqual(row["lane"], "pool")
        for holder in holders[1:]:
            self.release(holder)
        self.assertEqual(self.inspect("--status", "--json")["pool"]["busy"], 0)
        report = self.inspect("--queue-review")
        self.assertEqual(report["last_24h"]["pool"]["count"], 3)
        self.assertNotIn("votes", report)

    def test_unknown_cpu_room_is_not_an_idle_host(self):
        self.set_sensor(None, available_mib=4200)
        job = self.launch(["go", "build"])
        self.until(job, "/ ? cores")
        head = self.waiting_snapshot()["jobs"][0]
        self.assertIsNone(head["room_cores"])
        status = subprocess.check_output([queue.SCRIPT, "--status"], env=self.environment(),
                                         cwd=self.root, text=True, timeout=3)
        self.assertIn("/ ? cores", status)
        self.cancel(job)
        self.assertIsNone(self.records()[-1]["room_cores"])

    def test_memory_wait_allows_fitting_job_and_wakes(self):
        self.set_sensor(2, available_mib=7200)
        holder = self.holder("busy")
        wait = self.launch(["go", "build"])
        self.until(wait, "memory-wait")
        args = ["pytest", "test_local.py"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, workers=3)
        out, row = self.finished(self.launch(args))
        self.assertEqual((out, row["request_mib"]), ("pool 1 test_local.py", 188))
        self.release(holder)
        out, row = self.finished(wait)
        self.assertEqual(out, "pool 1 build -p=1")
        self.assertEqual(row["decision"], "memory-tight")

    def test_missing_program_skips_contended_locks_and_keeps_exit_status(self):
        self.hold("dev-limit-shared.lock")
        self.set_sensor(98)
        job = self.launch(["missing-executable"], mode="--exclusive")
        out, err = job.communicate(timeout=2)
        self.assertEqual((job.returncode, out), (127, ""), err)
        row = self.records()[-1]
        self.assertEqual((row["slot"], row["run_ms"], row["preflight"]), (None, None, 127))

    def test_failed_spawn_and_child_exit_126_are_distinct(self):
        program = self.root / "not-executable"
        program.write_text("#!/bin/sh\nexit 0\n")
        program.chmod(0o600)
        for cmd in ([str(program)], ["/bin/sh", "-c", "exit 126"]):
            job = self.launch(cmd)
            out, err = job.communicate(timeout=3)
            self.assertEqual((job.returncode, out), (126, ""), err)
        failed, ran = self.records()[-2:]
        self.assertIsNone(failed["run_ms"])
        self.assertIsNotNone(ran["run_ms"])
        recent = self.inspect("--status", "--json")["recent_hour"]
        self.assertEqual(recent["started"]["count"], 1)
        self.assertEqual(recent["unstarted_reasons"]["other"], 1)

    def test_pool_wait_does_not_pin_worktree_and_retry_rechecks_owner(self):
        repo = queue.QueueTests.worktree(self, "repo")
        script = repo / "push-gate.sh"
        script.write_text("echo done\n")
        args = ["/bin/bash", "push-gate.sh"]
        names = self.explain(args, cwd=repo)["fixture_locks"]
        self.assertEqual(len(names), 1)
        self.assertIn("worktree", names[0])
        self.set_sensor(0, available_mib=4200)
        first = self.launch(args, cwd=repo)
        self.until(first, "memory-wait")
        # Wait for the recheck after the release watcher was armed.
        time.sleep(.1)
        owner = self.hold(names[0])
        self.set_sensor(0)
        self.until(first, "waiting for worktree lock", timeout=4)
        self.assertIsNone(first.poll())
        self.assertEqual(self.inspect("--status", "--json")["pool"]["busy"], 0)
        time.sleep(.08)
        fcntl.flock(owner, fcntl.LOCK_UN)
        out, row = self.finished(first)
        self.assertEqual(out, "done")
        self.assertEqual(row["lock_scopes"], ["worktree"])
        self.assertGreaterEqual(row["lock_wait_ms"]["worktree"], 60)
        self.assertGreaterEqual(row["blocked"]["memory-wait"], 1)
        self.assertGreater(row["max_memory_gap_mib"], 0)
        report = self.inspect("--queue-review")["last_24h"]
        self.assertEqual(report["started_lock_ms"], row["exclusive_ms"])
        self.assertEqual(report["started_after_locks"]["total_ms"],
                         row["wait_ms"]-row["exclusive_ms"])

    def test_released_machine_prefers_earlier_runnable_job_on_retry(self):
        self.set_sensor(95)
        head = self.launch([sys.executable, "hold.py", "first"], mode="--exclusive")
        self.until(head, "busy")
        time.sleep(.12)
        # The younger job gets to the gate before the old timer fires.
        self.set_sensor(0)
        tail = self.launch([sys.executable, "hold.py", "second"], mode="--exclusive")
        self.until(tail, "fairness")
        self.ready(self.root / "first")
        self.assertFalse((self.root / "second").exists())
        self.release((head, "first"))
        self.ready(self.root / "second")
        self.release((tail, "second"))
        self.assertGreater(self.records()[-1]["fairness_ms"], 0)

    def test_lower_worker_point_can_fit_after_wait_without_weakening_pressure(self):
        args = ["go", "build"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        for offset, workers in enumerate((1, 5, 5)):
            self.add_runs(key, count=1, workers=workers, cpu_cores=workers-.1,
                          queued_at=time.time()-100+offset)
        os.write(self.hold("dev-limit-pool-1.lock"), b"[8,1024,1]")
        self.set_sensor(95)
        job = self.launch(args)
        self.until(job, "busy")
        time.sleep(2.1)
        self.assertIsNone(job.poll())
        self.set_sensor(0)
        out, row = self.finished(job, timeout=4)
        self.assertEqual(out, "pool 1 build -p=1")
        self.assertEqual((row["request_cores"], row["decision"]), (1, "scaled-history"))

    def test_smaller_pool_bounds_a_scaled_claim_from_old_history(self):
        args = ["go", "build"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        for offset, workers in enumerate((5, 8, 8)):
            self.add_runs(key, count=1, workers=workers, cpu_cores=workers-.1,
                          queued_at=time.time()-100+offset)
        self.set_sensor(95, cores=4)
        self.assertEqual(self.explain(args)["settled_cores"], 5)
        child = self.launch(args)
        self.until(child, "waiting (busy)")
        time.sleep(2.1)
        self.set_sensor(0, cores=4)
        _, row = self.finished(child, timeout=4)
        self.assertEqual((row["workers"], row["request_cores"]), (1, 3))

    def test_second_lock_wait_does_not_pin_first(self):
        repo = queue.QueueTests.worktree(self, "repo")
        args = ["/bin/bash", "-c", "echo ok"]
        names = self.explain(args, cwd=repo, mode="--exclusive")["fixture_locks"]
        self.assertEqual(len(names), 2)
        machine = self.hold(names[-1])
        job = self.launch(args, cwd=repo, mode="--exclusive")
        self.until(job, "waiting for machine lock")
        worktree = self.hold(names[0])
        fcntl.flock(machine, fcntl.LOCK_UN)
        self.until(job, "waiting for worktree lock")
        fcntl.flock(machine, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fcntl.flock(machine, fcntl.LOCK_UN)
        fcntl.flock(worktree, fcntl.LOCK_UN)
        self.assertEqual(self.finished(job)[0], "ok")

    def test_proven_workers_can_exceed_only_the_proportional_memory_share(self):
        args = ["go", "build", "./example"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, workers=5, cpu_cores=4.6, peak_mib=500, run_ms=2300)
        self.set_sensor(2, available_mib=10000)
        _, row = self.finished(self.launch(args))
        self.assertEqual((row["workers"], row["decision"]), (5, "measured-memory"))
        self.set_sensor(2, available_mib=5000, memory="warning")
        _, row = self.finished(self.launch(args))
        self.assertEqual(row["workers"], 1)

    def test_pressure_script_drains_pool_then_retains_budget(self):
        # The loop is unreachable. No actual host pressure or production locks.
        p = self.root / "scenario.sh"
        p.write_text("if false; then\nwhile false; do yes > /dev/null & done\nfi\n"
                     f"exec '{sys.executable}' hold.py pressure\n")
        args = ["/bin/sh", str(p)]
        info = self.explain(args)
        self.assertTrue(info["pressure_test"])
        self.assertEqual((info["required_cores"], info["settled_cores"]), (10, 10))
        first = self.holder("first")
        load = self.launch(args)
        self.until(load, "cpu-wait")
        self.assertFalse((self.root / "pressure").exists())
        self.release(first)
        self.ready(self.root / "pressure")
        later = self.launch(["go", "build"])
        self.until(later, "cpu-wait")
        time.sleep(1.35)
        state = self.inspect("--status", "--json")
        self.assertEqual(state["pool"]["reserved_cores"], 10)
        self.assertIsNone(later.poll())
        self.release((load, "pressure"))
        self.finished(later, timeout=3)
        self.assertEqual(self.inspect("--status", "--json")["pool"]["busy"], 0)
        self.assertEqual(sum(r.get("pressure_test", False) for r in self.records()), 1)

    def test_busy_host_then_32_waiters_complete_once_without_starvation(self):
        # Each child is short and its exclusive marker catches duplicate exec.
        (self.root / "burst.py").write_text(
            "import sys,time\nfrom pathlib import Path\n"
            "Path(sys.argv[1]).touch(exist_ok=False)\ntime.sleep(.2)\n")
        self.set_sensor(95, ram_mib=65536, available_mib=61500)
        jobs = [self.launch([sys.executable, "burst.py", f"job-{i}"]) for i in range(32)]
        for job in jobs:
            self.until(job, "busy", timeout=7)
        self.assertEqual(self.waiting_snapshot()["count"], 32)
        self.set_sensor(0, ram_mib=65536, available_mib=61500)
        deadline = time.monotonic() + 15
        for job in jobs:
            _, err = job.communicate(timeout=max(.1, deadline-time.monotonic()))
            self.assertEqual(job.returncode, 0, err)
        rows = self.records()
        self.assertEqual(len(rows), 32)
        self.assertEqual(len(list(self.root.glob("job-*"))), 32)
        self.assertGreaterEqual(max(r["active"] for r in rows), 3)
        self.assertTrue(all(r["busy_empty_checks"] >= 1 for r in rows))
        state = self.inspect("--status", "--json")
        self.assertEqual(state["waiting"]["count"], 0)
        self.assertEqual(state["pool"]["reserved_cores"], 0)
        self.assertEqual(state["recent_hour"]["busy_empty_jobs"], 32)

    def test_concurrent_jobs_split_open_capacity_without_serializing(self):
        self.set_sensor(96)
        jobs = []
        for i in range(4):
            tag = "wave" + str(i)
            job = self.launch([sys.executable, "hold.py", tag])
            self.until(job, "busy")
            jobs.append((job, tag))
        self.set_sensor(0)
        for job, tag in jobs:
            self.ready(self.root / tag)
        self.assertEqual(self.inspect("--status", "--json")["pool"]["busy"], 4)
        for holder in jobs:
            self.release(holder)
        workers = [r["workers"] for r in self.records()]
        self.assertEqual(sum(workers), 10)
        self.assertLessEqual(max(workers) - min(workers), 1)

    def test_compound_burst_can_start_beside_an_existing_claim(self):
        self.set_sensor(37, cores=18, ram_mib=131072, available_mib=65000)
        os.write(self.hold("dev-limit-pool-1.lock"), b"[6,1024,1]")
        args = ["/bin/sh", "-c", "echo first && echo second"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, count=1, workers=2, run_ms=31646, cpu_cores=4.313,
                      peak_mib=7803, sustained_cores=13.9375)
        out, row = self.finished(self.launch(args))
        self.assertEqual(out.splitlines(), ["first", "second"])
        self.assertEqual((row["required_cores"], row["room_cores"]), (7, 8))
        self.assertEqual((row["workers"], row["decision"]), (2, "burst-share"))
        self.assertEqual((row["request_cores"], row["request_mib"]), (8, 9754))
        self.assertEqual(row["active"], 1)

    def test_aged_waiter_gets_first_turn_and_cancellation_returns_it(self):
        self.set_sensor(0)
        os.write(self.hold("dev-limit-pool-1.lock"), b"[9,1024,1]")
        args = ["go", "build"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, count=1, workers=4, cpu_cores=3.5)
        head = self.launch(args)
        self.until(head, "cpu-wait")
        time.sleep(2.1)
        tail = self.launch(["pytest", "test_local.py"])
        self.until(tail, "fairness")
        waiting = self.waiting_snapshot()
        self.assertEqual(waiting["count"], 2)
        self.assertGreaterEqual(waiting["oldest_ms"], 2000)
        self.assertEqual([j["reason"] for j in waiting["jobs"]], ["cpu-wait", "fairness"])
        self.assertEqual(waiting["jobs"][0]["required_cores"], 4)
        self.assertNotIn("pid", waiting["jobs"][0])
        self.cancel(head)
        out, _ = self.finished(tail, timeout=3)
        self.assertEqual(out, "pool 1 test_local.py")
        self.assertEqual(self.inspect("--status", "--json")["waiting"]["count"], 0)
        report = self.inspect("--queue-review")["last_24h"]
        self.assertEqual(report["unstarted"]["count"], 1)
        self.assertGreaterEqual(report["unstarted"]["total_ms"], 2000)
        self.assertEqual(report["started"]["count"], 2)

    def test_aged_head_starts_first_and_leaves_surplus_for_backfill(self):
        self.set_sensor(91)
        args = [sys.executable, "hold.py", "oldest"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, count=1, workers=4, cpu_cores=3.5)
        head = self.launch(args, mode="--single")
        self.until(head, "busy")
        time.sleep(2.1)
        # Five available cores. The younger job can use just the surplus,
        # regardless of which child observes the sensor change first.
        self.set_sensor(40)
        tail = self.launch([sys.executable, "hold.py", "backfill"])
        self.ready(self.root / "backfill")
        self.ready(self.root / "oldest")
        state = self.inspect("--status", "--json")
        self.assertEqual((state["pool"]["busy"], state["pool"]["reserved_cores"]), (2, 5))
        self.release((tail, "backfill"))
        self.assertEqual(self.records()[-1]["workers"], 1)
        self.release((head, "oldest"))

    def test_retry_reserves_actual_cpu_without_learning_a_worker_cap(self):
        args = ["go", "build"]
        key = queue.profile_key(self.root, args, self.explain(args)["kind"])
        self.add_runs(key, count=1, exit_code=1, workers=2, cpu_cores=3.95)
        _, row = self.finished(self.launch(args, mode="--single"))
        self.assertEqual((row["workers"], row["request_cores"], row["samples"]), (1, 4, 0))
        self.assertEqual(row["demand_cores"], 3.95)
        self.assertEqual(row["request_mib"], 2048)
        self.assertEqual(row["claim_stats"]["mean_cores"], 4)

    def test_waiter_uses_returned_capacity_while_owners_keep_running(self):
        self.set_sensor(0)
        holds = [self.holder(str(i)) for i in range(2)]
        self.set_sensor(0, available_mib=7500)
        initial = self.inspect("--status", "--json")
        self.assertEqual(initial["pool"]["reserved_cores"], 10)
        self.assertEqual(initial["room_mib"], 0)
        job = self.launch(["go", "build"])
        self.until(job, "cpu-wait")
        out, row = self.finished(job, timeout=13)
        self.assertTrue(all(p.poll() is None for p, _ in holds))
        self.assertEqual(row["active"], 2)
        self.assertEqual((out, row["decision"]), ("pool 1 build -p=1", "memory-tight"))
        state = self.inspect("--status", "--json")
        self.assertEqual(state["pool"]["reserved_cores"], 0.5)
        self.assertEqual(state["reserved_mib"], 256)
        for holder in holds:
            self.release(holder)
        for row, count in zip(self.records()[1:], (7, 3)):
            self.assertEqual(row["workers"], count)
            self.assertGreaterEqual(row["tree_samples"], 4)
            self.assertGreaterEqual(row["claim_stats"]["releases"], 1)
            self.assertLess(row["claim_stats"]["mean_mib"], row["request_mib"])
            self.assertGreaterEqual(row["scan_stats"]["max_processes"], 1)
            self.assertLessEqual(len(row["usage_trace"]), 32)
            self.assertFalse(row["partial_tree"])

    def test_failed_reservation_update_preserves_child_and_exit_status(self):
        child = self.launch([sys.executable, "hold.py", "owner"])
        self.ready(self.root / "owner")
        # Simulate a failed gate open only in this isolated temporary fixture.
        gate = self.root / "dev-limit-admission.lock"
        gate.rename(self.root / "saved-gate")
        gate.mkdir()
        self.until(child, "cannot update reservation", 10)
        self.assertIsNone(child.poll())
        self.release((child, "owner"))
        self.assertTrue(self.records()[-1]["partial_tree"])

    def test_disabled_history_still_reclaims_without_recording_usage(self):
        queue.atomic_json(self.config, {"adaptive": {"history": {"enabled": False}}})
        holder = self.holder("untracked")
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if self.inspect("--status", "--json")["reserved_mib"] == 128:
                    break
                time.sleep(.3)
            else:
                self.fail("running reservation did not shrink")
        finally:
            self.release(holder)
        row = self.records()[-1]
        for name in ("profile", "family", "usage_trace", "peak_mib"):
            self.assertNotIn(name, row)

    def test_vm_and_swap_guide_admission_without_pressure_sensor(self):
        self.set_sensor(5, memory=None)
        out, row = self.finished(self.launch(["go", "build"]))
        self.assertEqual(out, "pool 7 build -p=7")
        self.assertEqual(row["memory_source"], "vm-swap")
        self.assertIsNone(row["memory"])
        self.set_sensor(5, memory=None, swapouts=150)
        child = self.launch(["go", "build"])
        self.until(child, "recent-swapout")
        time.sleep(.08)  # Interrupt the first timed wait before a normal recheck.
        self.cancel(child)
        row = self.records()[-1]
        self.assertGreater(row["swap_ms"], 0)
        self.assertEqual(row["swap_ms"], row["memory_ms"])
        recent = self.inspect("--status", "--json")["recent_hour"]
        daily = self.inspect("--queue-review")["last_24h"]
        for summary in (recent, daily):
            self.assertEqual(summary["unstarted_reasons"]["interrupted"], 1)
            parts = summary["waits"]["unstarted"]
            self.assertGreater(parts["swap_ms"], 0)
            self.assertEqual(parts["swap_ms"], parts["memory_ms"])

    def test_recovered_sensor_replaces_the_previous_memory_source(self):
        self.set_sensor(95, memory=None)
        child = self.launch(["go", "build"])
        self.until(child, "waiting (busy)")
        self.set_sensor(5, memory="normal")
        _, row = self.finished(child, timeout=3)
        self.assertEqual(row["memory"], "normal")
        self.assertNotIn("memory_source", row)
        self.assertGreaterEqual(row["blocked"]["busy"], 1)

    def test_related_command_without_exact_history(self):
        for arg in ("a", "b", "c"):
            self.finished(self.launch(["go", "build", arg]))
        info = self.explain(["go", "build", "d"])
        self.assertEqual(info["reason"], "family-history")
        self.assertEqual(info["prediction"]["samples"], 3)
        self.assertEqual(self.explain(["go", "test", "a"])["prediction"]["samples"], 0)

    def test_unknown_memory_and_recent_swap(self):
        self.set_sensor(4, available_mib=None)
        out, row = self.finished(self.launch(["go", "build"]))
        self.assertEqual((row["workers"], row["decision"]), (1, "memory-unknown"))
        self.set_sensor(4)
        self.finished(self.launch(["go", "build"]))
        self.set_sensor(4, swapouts=128)
        child = self.launch(["go", "build"])
        self.until(child, "recent-swapout")
        self.cancel(child)

    def test_pressure_cancellation(self):
        for cpu, settings, reason in [(91, {}, "busy"), (2, dict(thermal="critical"), "busy"),
                                      (2, dict(memory="critical"), "memory-critical")]:
            self.set_sensor(cpu, **settings)
            child = self.launch(["go", "build"])
            self.until(child, f"waiting ({reason})")
            self.cancel(child)


if __name__ == "__main__":
    queue.SCRIPT = Path(sys.argv.pop(1)).resolve(strict=True)
    unittest.main()
