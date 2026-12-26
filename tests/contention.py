"""Run with python3 -B tests/contention.py /path/to/devq-fixture [-v].

Exercise real competing processes and release notifications. All commands,
locks, history, user configuration and sensor data belong to a private fixture.
"""
import fcntl
import os
import select
import signal
import subprocess
import sys
import time
import unittest
from pathlib import Path

import queue_compat as queue


# A speculative job costs at least one full core. On a two-core runner
# 2% + 50% still fits below the 55% expansion threshold.
IDLE_CPU = 2
CORES = os.sysconf("SC_NPROCESSORS_ONLN")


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
    set_sensor = queue.QueueTests.set_sensor

    def configure(self, heavy=2, adaptive=True):
        policy = dict(enabled=True, max_heavy=3, borrow_idle=True,
                      short_spare=self.short_spare, expand_below=55, reduce_at=70,
                      busy_at=85, stable_seconds=12,
                      history=dict(queue.HISTORY, recheck_seconds=2))
        queue.atomic_json(self.config, dict(workers=3, light_jobs=2,
                                            heavy_jobs=2, adaptive=policy))

    def environment(self):
        env = queue.QueueTests.environment(self)
        env["PATH"] = str(self.root)
        return env

    def setUp(self):
        self.short_spare = True
        queue.QueueTests.setUp(self)
        self.set_sensor(IDLE_CPU)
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

    def holder(self, tag, light=False):
        child = self.launch([sys.executable, "hold.py", tag],
                            mode="--light" if light else None)
        self.ready(self.root / tag)
        return child, tag

    def release(self, holder):
        child, tag = holder
        (self.root / (tag + ".go")).touch()
        _, err = child.communicate(timeout=3)
        self.assertEqual(child.returncode, 0, err)

    def until(self, child, text):
        deadline = time.monotonic() + 3
        data = bytearray()
        fd = child.stderr.fileno()
        while text.encode() not in data:
            timeout = max(0, deadline - time.monotonic())
            self.assertTrue(select.select([fd], [], [], timeout)[0], (text, data))
            chunk = os.read(fd, 4096)
            self.assertTrue(chunk, (text, data))
            data.extend(chunk)

    def pending(self, child, duration):
        with self.assertRaises(subprocess.TimeoutExpired):
            child.wait(timeout=duration)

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
        machine = self.launch(["adb", "install", "all"], mode="--heavy")
        self.until(machine, "waiting for machine lock")
        self.assertEqual(self.inspect("--status", "--json")["heavy"]["busy"], 1)
        self.release((sim, "first"))
        self.ready(self.root / "all")
        android = self.launch(["adb", "-s", "serial", "install", "android"])
        self.until(android, "waiting for machine lock")
        self.release((machine, "all"))
        self.ready(self.root / "android")
        self.release((android, "android"))
        self.assertFalse(any(self.inspect("--status", "--json")["mobile_locks"].values()))

    def test_debug_stream_skips_slots_and_history_but_dump_uses_light(self):
        stub = self.root / "adb"
        stub.write_text('#!/bin/sh\necho "${DEV_LIMIT_LANE:-direct} $*"\nexit 17\n')
        stub.chmod(0o700)
        self.hold("dev-limit-shared.lock")
        self.hold("dev-limit-admission.lock")
        args = ["adb", "-s", "example-serial", "logcat"]
        self.assertEqual(self.explain(args)["lane"], "direct")
        self.assertEqual(self.explain(args, mode="--heavy")["locks"], ["machine"])
        stream = self.launch(args)
        self.assertEqual(stream.communicate(timeout=2), ("direct -s example-serial logcat\n", ""))
        self.assertEqual(stream.returncode, 17)
        self.assertFalse(self.log.exists())
        dump = self.launch([*args, "-d"])
        self.assertEqual(dump.communicate(timeout=2)[0], "light -s example-serial logcat -d\n")
        self.assertEqual(dump.returncode, 17)
        self.assertNotIn("example-serial", self.log.read_text())

    def test_heavy_wakes_on_light_memory_release(self):
        light = self.holder("light", light=True)
        self.set_sensor(20, available=8192 + 4096)
        child = self.launch(["go", "build", "./heavy"])
        self.until(child, "memory-wait")
        self.pending(child, .07)
        self.release(light)
        _, row = self.finished(child)
        self.assertEqual((row["lane"], row["reserved_mib"]), ("heavy", 0))

    def test_full_light_then_memory_wait_wakes_on_heavy_release(self):
        heavy = self.holder("heavy")
        self.holder("one", light=True)
        second = self.holder("two", light=True)
        self.set_sensor(20, available=8192 + 2 * 768)
        child = self.launch([sys.executable, "-c", "pass"], mode="--light")
        self.until(child, "light queue")
        self.pending(child, .12)
        self.release(second)
        self.until(child, "memory-wait")
        self.pending(child, .07)
        self.release(heavy)
        _, row = self.finished(child)
        self.assertEqual((row["lane"], row["reserved_mib"]), ("light", 768))

    @unittest.skipIf(CORES < 2, "a borrowed worker needs a spare core")
    def test_borrow_retries_after_last_heavy_release(self):
        heavy = self.holder("heavy")
        self.holder("one", light=True)
        self.holder("two", light=True)
        child = self.launch(["pytest", "test_local.py"])
        self.until(child, "light queue")
        self.pending(child, .60)  # First 250 ms probe must fail with one heavy active.
        self.release(heavy)
        _, row = self.finished(child)
        self.assertEqual((row["decision"], row["lane"], row["workers"]),
                         ("borrowed-heavy", "heavy", 1))
        self.assertEqual(row["request_mib"], 4096)

    def test_cancel_behind_gate_releases_waiter_and_exclusive_lock(self):
        gate = self.hold("dev-limit-admission.lock")
        for mode in (None, "--heavy"):
            # A script can transfer to light, while --heavy takes a machine
            # lock and waits directly. Cancellation must release both kinds.
            child = self.launch([sys.executable, "hold.py", "never"], mode=mode)
            self.until(child, "waiting behind")
            self.cancel(child)
            self.assertFalse((self.root / "never").exists())
        successor = self.launch(["go", "build", "./next"], mode="--heavy")
        self.until(successor, "waiting behind")
        fcntl.flock(gate, fcntl.LOCK_UN)
        _, row = self.finished(successor)
        self.assertEqual((row["lane"], row["slot"]), ("heavy", 1))
        self.hold("dev-limit-admission.lock")
        self.hold("dev-limit-shared.lock")

    def build(self, target, samples=3, partial=False):
        args = ["go", "build", "./" + target]
        before = self.explain(args)
        self.assertEqual(before["lane"], "heavy")
        key = queue.profile_key(self.root, args, before["kind"])
        self.add_runs(key, count=samples, partial_tree=partial)
        after = self.explain(args)
        self.assertEqual(after["prediction"]["samples"], samples)
        self.assertEqual((after["lane"], after["reason"]), ("heavy", before["reason"]))
        return args

    @unittest.skipIf(CORES < 2, "a spare worker needs a spare core")
    def test_short_spare_is_a_heavy_slot_and_caps_go(self):
        self.holder("one")
        self.holder("two")
        args = self.build("short")
        out, row = self.finished(self.launch(args))
        self.assertEqual(out, "heavy 1 build -p=1 ./short")
        self.assertEqual((row["lane"], row["workers"], row["decision"], row["slot"]),
                         ("heavy", 1, "short-spare", 3))
        self.assertEqual((row["samples"], row["active"]), (3, 2))
        self.assertGreaterEqual(row["wait_ms"], 220)
        self.assertNotIn("moved_ms", row)
        self.assertEqual(self.explain(args)["lane"], "heavy")

    def test_short_spare_requires_evidence_and_headroom(self):
        self.holder("one")
        self.holder("two")
        # 0.5 predicted cores fit under 55%, but charging one full core does not.
        boundary = max(0, 55 - 75 / CORES)
        for tag, changes, samples, partial in [
            ("disabled", {}, 3, False),
            ("unknown", {}, 0, False),
            ("insufficient", {}, 2, False),
            ("incomplete", {}, 3, True),
            ("tight", dict(available_mib=8192 + 2 * 4096 + 200), 3, False),
            ("busy", dict(cpu_pct=90), 3, False),
            ("projected", dict(cpu_pct=boundary), 3, False),
            ("warm", dict(thermal="fair"), 3, False),
            ("warning", dict(memory="warning"), 3, False),
            ("no-cpu", dict(cpu_pct=None), 3, False),
            ("no-thermal", dict(thermal=None), 3, False),
            ("no-memory", dict(memory=None), 3, False),
            ("no-vm", dict(available_mib=None), 3, False),
        ]:
            with self.subTest(tag=tag):
                self.short_spare = tag != "disabled"
                self.configure()
                host = dict(available_mib=32000, swapouts=0, memory="normal",
                            thermal="nominal", cpu_pct=IDLE_CPU)
                queue.atomic_json(self.host, dict(host, **changes))
                child = self.launch(self.build(tag, samples, partial))
                self.until(child, "heavy queue")
                self.pending(child, .55)
                self.cancel(child)


if __name__ == "__main__":
    queue.SCRIPT = Path(sys.argv.pop(1)).resolve(strict=True)
    unittest.main()
