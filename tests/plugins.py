"""Plugin discovery and behavior. Run python3 -B tests/plugins.py PATH_TO_DEVQ."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


DEVQ = Path(sys.argv.pop(1)).absolute() if __name__ == "__main__" else None


@unittest.skipUnless(sys.platform == "darwin", "native macOS CLI")
class PluginTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="devq-plugins-")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.env = dict(HOME=str(self.home), PATH=os.environ["PATH"], TMPDIR=str(self.home))
        config = self.home / ".config/devq"
        config.mkdir(parents=True)
        (config / "config.json").write_text('{"workers":4}')
        self.plugins = config / "plugins.d"
        self.repo = self.home / "repo"
        self.app = self.repo / "app"
        self.app.mkdir(parents=True)
        (self.repo / ".git").mkdir()
        self.marker = self.repo / "package.json"
        self.marker.write_text("{}")

    def call(self, *args, cwd=None, payload=None, code=0, **env):
        data = json.dumps(payload).encode() if payload is not None else b""
        result = subprocess.run(
            [DEVQ, *args], input=data, capture_output=True, cwd=cwd or self.app,
            env=dict(self.env, **env), timeout=5,
        )
        self.assertEqual(result.returncode, code, result.stderr)
        return result.stdout

    def install(self, name, *rules, filename=None, **settings):
        self.plugins.mkdir(exist_ok=True)
        path = self.plugins / (filename or name + ".json")
        plugin = dict(version=1, name=name, rules=rules, **settings)
        path.write_text(json.dumps(plugin))
        return path

    def explain(self, *args, cwd=None):
        return json.loads(self.call("--explain", "--", *args, cwd=cwd))

    def budget(self, limit=4):
        # The production binary sees the runner's real CPU budget.
        return min(limit, json.loads(self.call("--show-policy"))["adaptive"]["pool_cores"])

    def listed(self):
        return [(p["name"], p["enabled"]) for p in json.loads(self.call("plugins", "--json"))]

    def test_discovery_order_and_isolation(self):
        for folder in (self.plugins.parent, self.repo / ".config/devq/plugins.d"):
            folder.mkdir(parents=True, exist_ok=True)
            (folder / "other.json").write_text("{")
        self.assertEqual(self.listed(), [])
        rule = dict(command="worker", max_workers=2)
        self.install("alpha", rule, filename="20-alpha.json")
        self.install("zulu", rule, filename="10-zulu.json", enabled=False)
        (self.plugins / "draft.json.bak").write_text("{")
        self.assertEqual(self.listed(), [("zulu", False), ("alpha", True)])
        self.assertEqual(self.explain("worker")["plugins"], ["alpha"])

    def test_matching_requires_all_specified_fields(self):
        self.install("demo", dict(command="worker", args_prefix=["test", "unit"],
                                  marker="package.json", max_workers=1))
        ceiling = self.budget()
        report = self.explain("/tools/worker", "test", "unit", "--verbose")
        self.assertEqual(report["plugins"], ["demo"])
        self.assertEqual(report["worker_ceiling"], 1)
        for args in (("worker2", "test", "unit"), ("worker", "test"),
                     ("worker", "test", "units"), ("worker", "run", "test", "unit")):
            with self.subTest(args=args):
                other = self.explain(*args)
                self.assertEqual((other["plugins"], other["worker_ceiling"]), ([], ceiling))
        self.marker.unlink()
        (self.app / "package.json").touch()
        other = self.explain("worker", "test", "unit")
        self.assertEqual((other["plugins"], other["worker_ceiling"]), ([], ceiling))

    def test_conflicting_limits_and_reload(self):
        self.install("strict", dict(command="worker", max_workers=1))
        loose = dict(args_prefix=["test"], max_workers=3)
        path = self.install("loose", loose)
        report = self.explain("worker", "test")
        self.assertCountEqual(report["plugins"], ["strict", "loose"])
        self.assertEqual(report["worker_ceiling"], 1)
        self.install("strict", dict(command="worker", max_workers=1), enabled=False)
        report = self.explain("worker", "test")
        self.assertEqual((report["plugins"], report["worker_ceiling"]), (["loose"], self.budget(3)))
        path.rename(self.home / "loose.json")
        report = self.explain("worker", "test")
        self.assertEqual((report["plugins"], report["worker_ceiling"]), ([], self.budget()))

    def test_nested_worker_env_respects_parent_and_smaller_user_limit(self):
        worker = self.app / "worker"
        worker.write_text(
            '#!/bin/sh\nprintf "%s %s" "$DEV_LIMIT_WORKERS" "$TEST_WORKERS_OVERRIDE"\n'
        )
        worker.chmod(0o700)
        self.install("demo", dict(command="worker", max_workers=2,
                                  worker_env=["TEST_WORKERS_OVERRIDE"]))
        nested = dict(DEV_LIMIT_ACTIVE="1", DEV_LIMIT_LANE="pool", DEV_LIMIT_WORKERS="4")
        limit = self.budget(2)
        self.assertEqual(self.call("--", worker, **nested), f"{limit} {limit}".encode())
        nested["TEST_WORKERS_OVERRIDE"] = "1"
        self.assertEqual(self.call("--", worker, **nested).split()[-1], b"1")
        nested.update(DEV_LIMIT_WORKERS="1", TEST_WORKERS_OVERRIDE="8")
        self.assertEqual(self.call("--", worker, **nested), b"1 1")
        self.assertFalse((self.home / ".local/state").exists())

    def test_hook_uses_payload_cwd_and_skips_wrapped_calls(self):
        self.install("demo", dict(command="worker", args_prefix=["test"],
                                  marker="package.json", hook=True))

        def hook(command, cwd):
            payload = dict(tool_name="bash", tool_input=dict(command=command), cwd=str(cwd))
            return json.loads(self.call("--hook", cwd=self.home, payload=payload))

        decision = hook("worker test", self.app)["hookSpecificOutput"]
        self.assertEqual(decision["permissionDecision"], "deny")
        self.assertEqual(hook("worker test", self.home), {})
        for command in ("worker info", "devq -- worker test", "dev-limit -- worker test"):
            self.assertEqual(hook(command, self.app), {})

    def test_marker_scopes_port_locks_without_removing_device_lock(self):
        self.install("ports", dict(marker="package.json", isolated_ports=True))
        self.assertEqual(self.explain("pnpm", "test:e2e")["locks"], ["worktree"])
        self.assertEqual(self.explain("xcrun", "simctl", "list")["lane"], "pool")
        self.assertEqual(self.explain("xcrun", "simctl", "boot", "Example")["locks"],
                         ["worktree", "ios-simulator"])
        self.assertIn("machine", self.explain("xcrun", "simctl", "spawn", "booted", "tool")["locks"])
        self.marker.unlink()
        self.assertEqual(self.explain("pnpm", "test:e2e")["locks"], ["machine"])

    def test_invalid_configuration_is_rejected(self):
        self.plugins.mkdir()
        bad = self.plugins / "broken.json"
        bad.write_text("{")
        self.call("plugins", "--json", code=64)
        bad.unlink()
        for rule in (dict(max_workers=1), dict(marker="package.json", hook=True)):
            with self.subTest(rule=rule):
                self.install("bad", rule)
                self.call("plugins", "--json", code=64)

    def test_duplicate_names_are_rejected(self):
        rule = dict(command="worker", max_workers=2)
        self.install("demo", rule)
        self.install("demo", rule, filename="copy.json")
        self.call("plugins", "--json", code=64)
        self.call("--explain", "--", "worker", code=64)


if __name__ == "__main__":
    unittest.main()
