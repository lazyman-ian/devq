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
        self.until(job, "cpu-wait")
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
        self.cancel(child)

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
