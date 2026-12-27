"""Black-box tests for the production build. Run python3 -B tests/cli.py PATH_TO_DEVQ.

Configuration and state live in a temporary home. Only nested invocations
launch child commands here. The fixture suites exercise top-level admission,
signals and history under isolated locks.
"""

import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import unittest


DEVQ = Path(sys.argv.pop(1)).absolute() if __name__ == "__main__" else None


@unittest.skipUnless(sys.platform == "darwin", "native macOS CLI")
class CliTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="devq-cli-")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.env = dict(HOME=str(self.home), PATH=os.environ["PATH"], TMPDIR=str(self.home))
        self.config = self.home / ".config/devq/config.json"
        self.legacy_config = self.home / ".agents/config/local-workloads.json"
        self.legacy = self.home / "dev-limit"
        self.legacy.symlink_to(DEVQ)

    def call(self, *args, program=DEVQ, data=b"", code=0, **env):
        result = subprocess.run(
            [program, *args], cwd=self.home, input=data, capture_output=True,
            env=dict(self.env, **env), timeout=10,
        )
        self.assertEqual(result.returncode, code, result.stderr)
        return result.stdout

    @staticmethod
    def configure(path, **values):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(values))

    def test_clean_install(self):
        version = self.call("--version")
        self.assertEqual(self.call("-V"), version)
        self.assertRegex(version, rb"^devq \d+\.\d+\.\d+")
        self.assertIn(b"devq", self.call("--help"))
        self.assertIn(b"pool", self.call())
        self.assertIn("pool", json.loads(self.call("status", "--json")))
        self.assertIn("pool", json.loads(self.call("--status", "--json", program=self.legacy)))
        self.call(program=self.legacy, code=64)
        self.call("status", "--json", "--json", code=64)
        self.assertFalse(self.config.exists())
        self.assertFalse(self.legacy_config.exists())

    def test_production_ignores_test_overrides(self):
        trap = self.home / "fake.lock"
        policy = json.loads(self.call(
            "--show-policy", DEVQ_FIXTURE_LOCK=str(trap),
            DEVQ_FIXTURE_HOST=str(self.home / "missing.json"),
        ))
        self.assertNotEqual(policy["lock_file"], str(trap))
        self.assertFalse(trap.exists())
        self.assertGreater(policy["workers"], 0)
        self.assertEqual(
            json.loads(self.call("--show-policy", program=self.legacy))["lock_file"],
            policy["lock_file"],
        )

    def pool_budget(self):
        return json.loads(self.call("--show-policy"))["adaptive"]["pool_cores"]

    def test_config_precedence_and_errors(self):
        self.configure(self.legacy_config, workers=1)
        self.assertEqual(json.loads(self.call("--show-policy"))["workers"], 1)
        self.configure(self.config, workers=4)
        status = json.loads(self.call("status", "--json"))
        budget = max(1, status["pool"]["cores"] * 85 // 100)
        self.assertEqual(self.pool_budget(), budget)
        self.assertEqual(status["workers"], min(4, budget))
        self.assertNotIn("light",status)
        self.assertNotIn("heavy",status)
        for bad in ("{", '{"workers":0}', '{"workers":false}'):
            with self.subTest(bad=bad):
                self.config.write_text(bad)
                self.call("--show-policy", code=64)
                self.call("--", "touch", "should-not-run", code=64, DEV_LIMIT_ACTIVE="1")
                self.assertFalse((self.home / "should-not-run").exists())

    def test_literal_script_and_background_load_detection(self):
        def blocked(command):
            body = dict(tool_name="Bash", cwd=str(self.home), tool_input=dict(command=command))
            return bool(json.loads(self.call("--hook",data=json.dumps(body).encode())))
        script = self.home / "scenario.sh"
        script.write_text("echo harmless\n# jest\ncat <<'EOF'\njest foo\nEOF\n")
        self.assertFalse(blocked("sh scenario.sh"))
        script.write_text("TEST_LEDGER=off node_modules/.bin/jest tests/a\n")
        self.assertTrue(blocked("sh scenario.sh"))
        self.assertFalse(blocked("devq -- sh scenario.sh"))
        self.assertFalse(blocked("bash -n scenario.sh"))
        self.assertFalse(blocked("cat scenario.sh"))
        self.assertFalse(blocked("sh scenario.sh --help"))
        script.write_text("while [ $i -lt 36 ]; do yes > /dev/null & P=1; done\n")
        self.assertTrue(blocked("sh scenario.sh 1 5"))
        self.assertTrue(blocked("./scenario.sh 1 5"))
        self.assertTrue(blocked("bash -lc 'cd . && sh scenario.sh 1 5'"))
        self.assertTrue(json.loads(self.call("--explain", "--", "bash", "-lc", "cd . && sh scenario.sh 1 5"))["pressure_test"])
        self.assertTrue(blocked("stress-ng --cpu 2 --timeout 10s"))
        self.assertTrue(json.loads(self.call("--explain", "--", "sh", "scenario.sh"))["pressure_test"])
        script.write_text("jest foo\n"+" "*32768)
        self.assertFalse(blocked("sh scenario.sh"))
        script.unlink()
        os.mkfifo(script)
        self.assertFalse(blocked("sh scenario.sh"))

    def test_explain_never_executes(self):
        self.configure(self.config, workers=2)
        self.assertIn(b"pool", self.call("why", "--", "touch", "not-created"))
        report = json.loads(self.call("--explain", "--", "touch", "not-created"))
        self.assertEqual((report["lane"], report["worker_ceiling"]), ("pool", min(2, self.pool_budget())))
        self.assertFalse((self.home / "not-created").exists())

    def test_max_wait_is_an_optional_queue_setting_only(self):
        for args, ms in [
            (["--single", "--max-wait", "150ms"], 150),
            (["--max-wait=2s", "--single"], 2000),
            (["--max-wait", "1m"], 60000),
        ]:
            with self.subTest(args=args):
                info = json.loads(self.call("--explain", *args, "--", "cargo", "test"))
                self.assertEqual(info.get("max_wait_ms"), ms)
                if "--single" in args:
                    self.assertEqual(info["worker_ceiling"], 1)
                self.assertIn(f"max wait {ms}ms".encode(), self.call("why", *args, "--", "cargo", "test"))
        self.assertNotIn("max_wait_ms", json.loads(self.call("--explain", "--", "cargo", "test")))
        self.assertEqual(self.call("--max-wait=1ms", "--", "/bin/echo", "--max-wait", "2s",
                                   DEV_LIMIT_ACTIVE="1"), b"--max-wait 2s\n")
        for invalid in ([], ["0s"], ["10"], ["-1s"], ["1.5m"], ["+5ms"], ["2days"],
                        ["18446744073709551615m"], ["1s", "--max-wait=2s"]):
            with self.subTest(invalid=invalid):
                self.call("--explain", "--max-wait", *invalid, "--", "cargo", "test", code=64)

    def test_hooks_only_deny_unwrapped_finite_jobs(self):
        for name, field in (("Bash", "command"), ("bash", "command"), ("exec_command", "cmd")):
            for command, deny in (
                ("pnpm verify", True),
                ("devq -- pnpm verify", False),
                ("dev-limit -- pnpm verify", False),
                ("devq -- pnpm test && cargo test", True),
                ("git status", False),
                ("cargo watch -x test", False),
                ("command -v pytest", False),
                ("command -V gradle", False),
                ("command -pv make", False),
                ("command -p -V -- ninja", False),
                ("env CI=1 bash -lc 'command -Vp pytest'", False),
                ("command -v pytest && pytest", True),
                ("command -V make || env CI=1 command -p make test", True),
                ("command -- pytest -v", True),
                ("env -v pytest", True),
                ("gradle --status", False),
                ("env -u CI ./gradlew --stop", False),
                ("./gradlew --status && ./gradlew :app:test", True),
                ("gradle build --status", True),
                ("./gradlew --stop :app:assembleDebug", True),
                ("xcodebuild -showBuildSettings", False),
                ("xcrun --sdk iphonesimulator xcodebuild -scheme App test -showBuildSettings", False),
                ("xcodebuild -scheme App -showdestinations", False),
                ("xcodebuild -scheme App -showTestPlans", False),
                ("xcodebuild -showBuildSettings && xcrun xcodebuild build", True),
                ("xcodebuild -scheme App -showBuildTimingSummary build", True),
                ("xcrun simctl install booted App.app", True),
                ("xcrun devicectl device process launch -d Example demo", True),
                ("xcrun devicectl device process launch --console -d Example demo", False),
                ("adb -s serial install -r app.apk", True),
                ("adb -s serial logcat", False),
            ):
                with self.subTest(tool=name, command=command):
                    payload = {"tool_name": name, "tool_input": {field: command}}
                    reply = json.loads(self.call("--hook", data=json.dumps(payload).encode()))
                    if deny:
                        result = reply["hookSpecificOutput"]
                        self.assertEqual(result["hookEventName"], "PreToolUse")
                        self.assertEqual(result["permissionDecision"], "deny")
                        self.assertIn("devq", result["permissionDecisionReason"])
                        self.assertNotIn("updatedInput", result)
                    else:
                        self.assertEqual(reply, {})
        for data in (b"{", b"null", b'{"tool_name":"Read","tool_input":{"command":"make"}}'):
            self.assertEqual(json.loads(self.call("--hook", data=data)), {})
        self.assertFalse((self.home / ".local/state").exists())

    def test_nested_execution_preserves_streams_status_and_worker_budget(self):
        self.configure(self.config, workers=4)
        nested = dict(DEV_LIMIT_ACTIVE="1", DEV_LIMIT_WORKERS="2", DEV_LIMIT_LANE="pool")
        script = 'printf "%s %s\\n" "$DEV_LIMIT_LANE" "$DEV_LIMIT_WORKERS"; /bin/cat; exit 37'
        raw = b"line one\n\x00\xff\n"
        output = self.call("--", "/bin/sh", "-c", script, data=raw, code=37, **nested)
        self.assertEqual(output, f"pool {min(2, self.pool_budget())}\n".encode() + raw)
        arg = b"spaces \xff\xe8\xa1\x8c"
        self.assertEqual(self.call("--", "/usr/bin/printf", "%s", arg, **nested), arg)
        self.assertFalse((self.home / ".local/state").exists())

    def test_status_watch_outputs_json_lines_and_handles_sigint(self):
        with subprocess.Popen(
            [DEVQ, "status", "--json", "--watch"], cwd=self.home, env=self.env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as child:
            try:
                frames = []
                for _ in range(2):
                    self.assertTrue(select.select([child.stdout], [], [], 8)[0])
                    frames.append(json.loads(child.stdout.readline()))
                self.assertIsNone(frames[0]["cpu_pct"])
                self.assertLess(frames[0]["timestamp"], frames[1]["timestamp"])
                child.send_signal(signal.SIGINT)
                _, err = child.communicate(timeout=5)
                self.assertEqual(child.returncode, 0, err)
            finally:
                if child.poll() is None:
                    child.kill()


if __name__ == "__main__":
    unittest.main()
