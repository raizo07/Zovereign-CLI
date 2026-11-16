#!/usr/bin/env python3
"""Tests for cli/zovereign: decision logic plus full flows against a fake Docker."""

import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import platform
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

REPO = Path(__file__).resolve().parents[1]
CLI = REPO / "cli" / "zovereign"
FAKE = Path(os.environ.get("FAKE_DOCKER_SOURCE", REPO / "tests" / "fake_docker.py"))


def load_cli():
    spec = importlib.util.spec_from_loader("zovereign_cli", importlib.machinery.SourceFileLoader("zovereign_cli", str(CLI)))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


zov = load_cli()


class PureTests(unittest.TestCase):
    """No Docker involved: assert the decisions and the exact docker arguments."""

    def test_run_args_keep_the_volume_and_never_bind_or_remove_it(self):
        cfg = dict(zov.CONFIG_DEFAULTS)
        args = zov.build_run_args(cfg, "img:latest", "sha256:abc")
        joined = " ".join(args)
        self.assertIn("type=volume,src=zovereign-data,dst=/data", joined)
        self.assertIn("--restart unless-stopped", joined)
        self.assertIn("--stop-timeout 120", joined)
        self.assertIn("127.0.0.1:9067:9067", joined)
        self.assertIn("dev.zovereign.managed=1", joined)
        for forbidden in (" -v ", "volume rm", "--rm", "prune"):
            self.assertNotIn(forbidden, " %s " % joined)

    def test_component_reset_touches_only_that_component(self):
        cfg = dict(zov.CONFIG_DEFAULTS)
        args = zov.reset_component_args(cfg, "img:latest", "zakura")
        script = args[-1]
        self.assertEqual(script, "rm -rf /data/zakura && echo removed")
        self.assertNotIn("/data/lightwalletd", script)
        self.assertIn("type=volume,src=zovereign-data,dst=/data", " ".join(args))
        self.assertNotIn("volume", args[0])
        with self.assertRaises(ValueError):
            zov.reset_component_args(cfg, "img:latest", "../escape")

    def test_volume_deletion_is_a_separate_explicit_call(self):
        cfg = dict(zov.CONFIG_DEFAULTS)
        self.assertEqual(zov.purge_volume_args(cfg), ["volume", "rm", "zovereign-data"])
        self.assertNotIn("volume", zov.build_run_args(cfg, "img:latest"))

    def test_storage_thresholds(self):
        status, _, _ = zov.check_storage(100, 500, True)
        self.assertEqual(status, "fail")
        status, _, _ = zov.check_storage(600, 500, True)
        self.assertEqual(status, "warn")
        status, _, _ = zov.check_storage(2000, 500, True)
        self.assertEqual(status, "ok")
        # With data already restored almost no free space is required.
        status, _, _ = zov.check_storage(6, 500, False)
        self.assertEqual(status, "ok")
        status, _, _ = zov.check_storage(1, 500, False)
        self.assertEqual(status, "fail")

    def test_log_signatures_map_to_safe_first_actions(self):
        findings = zov.scan_logs("ERROR: Snapshot checksum mismatch; discarded the corrupt archive")
        self.assertEqual(findings[0]["code"], "corrupt_archive")
        findings = zov.scan_logs("ERROR: lightwalletd bootstrap is incomplete; refusing to replace it")
        self.assertEqual(findings[0]["code"], "incomplete_database")
        self.assertEqual(zov.scan_logs("all good"), [])

    def test_diagnose_detects_incomplete_database(self):
        probe = {"components": {"zakura": {"marker": True, "valid": False, "detail": "database missing or incomplete"},
                                "lightwalletd": {"marker": True, "valid": True}}}
        state = {"Config": {"Labels": {"dev.zovereign.managed": "1"}},
                 "State": {"Running": True, "Health": {"Status": "starting"}}, "RestartCount": 0}
        findings = zov.diagnose(dict(zov.CONFIG_DEFAULTS), state, probe, "")
        self.assertEqual(findings[0]["action"], "reset_zakura")

    def test_diagnose_refuses_an_unmanaged_container(self):
        state = {"Config": {"Labels": {}}, "State": {"Running": True}, "RestartCount": 0}
        findings = zov.diagnose(dict(zov.CONFIG_DEFAULTS), state, {}, "")
        self.assertEqual(findings[0]["action"], "none")
        self.assertIn("not created by zovereign", findings[0]["title"])

    def test_diagnose_missing_container_only_recreates(self):
        findings = zov.diagnose(dict(zov.CONFIG_DEFAULTS), None, {}, "")
        self.assertEqual(findings[0]["action"], "recreate")

    def test_diagnose_healthy_is_quiet(self):
        probe = {"components": {"zakura": {"marker": True, "valid": True},
                                "lightwalletd": {"marker": True, "valid": True}}}
        state = {"Config": {"Labels": {"dev.zovereign.managed": "1"}},
                 "State": {"Running": True, "Health": {"Status": "healthy"}}, "RestartCount": 0}
        findings = zov.diagnose(dict(zov.CONFIG_DEFAULTS), state, probe, "")
        self.assertEqual(findings[0]["severity"], "ok")

    def test_service_unit_runs_the_daemon(self):
        plist = zov.service_unit("Darwin", "/usr/bin/python3", "/opt/zovereign")
        self.assertIn("<string>daemon</string>", plist)
        self.assertIn("dev.zovereign.agent", plist)
        self.assertIn("KeepAlive", plist)
        unit = zov.service_unit("Linux", "/usr/bin/python3", "/opt/zovereign")
        self.assertIn("ExecStart=/usr/bin/python3 /opt/zovereign daemon", unit)
        self.assertIn("Restart=always", unit)

    def test_probe_script_checks_the_same_layout_as_the_image(self):
        self.assertIn("state/v%s/mainnet", zov.PROBE_SCRIPT)
        self.assertIn("CURRENT", zov.PROBE_SCRIPT)
        self.assertIn("MANIFEST-", zov.PROBE_SCRIPT)
        self.assertIn("blocks", zov.PROBE_SCRIPT)
        self.assertIn("lengths", zov.PROBE_SCRIPT)


class FakeDockerCase(unittest.TestCase):
    """Drives the real CLI as a subprocess with a stateful fake docker on PATH."""

    allow_volume_rm = False

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        base = Path(self.temporary.name)
        self.home = base / "home"
        self.bin = base / "bin"
        self.bin.mkdir()
        shutil = __import__("shutil")
        shutil.copy(str(FAKE), str(self.bin / "docker"))
        (self.bin / "docker").chmod(0o755)
        # Never let a test touch the real service manager.
        (self.bin / "launchctl").write_text("#!/bin/sh\nexit 0\n")
        (self.bin / "systemctl").write_text("#!/bin/sh\nexit 0\n")
        for name in ("launchctl", "systemctl"):
            (self.bin / name).chmod(0o755)
        self.fake_state = base / "docker-state.json"
        self.fake_log = base / "docker-args.log"
        self.launchd = base / "LaunchAgents"
        self.systemd = base / "systemd"
        self.env = {
            **os.environ,
            "PATH": "%s:%s" % (self.bin, os.environ.get("PATH", "")),
            "ZOVEREIGN_HOME": str(self.home),
            "ZOVEREIGN_LAUNCHD_DIR": str(self.launchd),
            "ZOVEREIGN_SYSTEMD_DIR": str(self.systemd),
            "FAKE_DOCKER_STATE": str(self.fake_state),
            "FAKE_DOCKER_LOG": str(self.fake_log),
            "NO_COLOR": "1",
        }
        self.env.pop("DOCKER_CONFIG", None)

    def tearDown(self):
        invocations = self.calls()
        flat = [" ".join(call) for call in invocations]
        if not self.allow_volume_rm:
            for text in flat:
                self.assertNotIn("volume rm", text, "the CLI deleted a volume")
                self.assertNotIn("prune", text, "the CLI pruned something")
                self.assertNotIn("down -v", text)
        self.temporary.cleanup()

    def calls(self):
        if not self.fake_log.exists():
            return []
        return [json.loads(line) for line in self.fake_log.read_text().splitlines()]

    def fake(self):
        return json.loads(self.fake_state.read_text()) if self.fake_state.exists() else {}

    def seed(self, **changes):
        state = self.fake()
        state.update(changes)
        self.fake_state.write_text(json.dumps(state))

    def run_cli(self, *args, timeout=180):
        return subprocess.run([sys.executable, str(CLI), *args], env=self.env,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)

    def install(self, *extra):
        return self.run_cli("install", "-y", "--min-free-gb", "0", *extra)

    def status_json(self):
        result = self.run_cli("status", "--json")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return json.loads(result.stdout)


class CheckTests(FakeDockerCase):
    def test_check_reports_capabilities(self):
        result = self.run_cli("check", "--min-free-gb", "0")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("docker", result.stdout)
        self.assertIn("architecture", result.stdout)
        self.assertIn("This machine can run zovereign", result.stdout)

    def test_check_fails_on_a_machine_without_enough_space(self):
        result = self.run_cli("check", "--min-free-gb", "100000")
        self.assertEqual(result.returncode, 3, result.stdout)
        self.assertIn("storage", result.stdout)
        self.assertIn("not ready", result.stdout)


class InstallTests(FakeDockerCase):
    def test_refuses_non_interactive_install_without_yes(self):
        result = self.run_cli("install", "--min-free-gb", "0")
        self.assertEqual(result.returncode, 3, result.stdout)
        self.assertIn("Refusing to install", result.stdout)
        self.assertEqual(self.fake().get("containers") or {}, {})
        self.assertEqual(self.calls(), [], "nothing should touch docker")

    def test_dry_run_changes_nothing(self):
        result = self.install("--dry-run")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("Dry run complete", result.stdout)
        self.assertEqual(self.fake().get("containers") or {}, {})

    def test_install_creates_volume_and_container(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("healthy", result.stdout.lower())
        containers = self.fake()["containers"]
        self.assertIn("zovereign", containers)
        self.assertIn("zovereign-data", self.fake()["volumes"])
        self.assertEqual(containers["zovereign"]["Config"]["Labels"]["dev.zovereign.managed"], "1")
        state = json.loads((self.home / "state.json").read_text())
        self.assertEqual(state["image"], "ghcr.io/zcashlabs/zovereign:latest")
        self.assertTrue(state["digest"].startswith("sha256:"))
        self.assertIn("installed_at", state)

    def test_install_reuses_an_existing_restore(self):
        self.install()
        self.seed(containers={})
        self.seed(probe={"status": {"phase": "installed"},
                         "components": {"zakura": {"valid": True, "marker": True, "present": True},
                                        "lightwalletd": {"valid": True, "marker": True, "present": True}}})
        pulls_before = self.fake()["pulls"]
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("No snapshot is downloaded again", result.stdout)
        self.assertEqual(self.fake()["pulls"], pulls_before)


class StatusTests(FakeDockerCase):
    def test_status_reports_progress_and_components(self):
        self.install()
        self.seed(probe={"status": {"phase": "download", "kind": "zakura", "done_bytes": 128 * 1024**3,
                                    "total_bytes": 256 * 1024**3, "bytes_per_second": 54 * 1024**2,
                                    "eta_seconds": 2400, "message": "zakura snapshot 50%"},
                         "components": {"zakura": {"valid": False, "marker": False, "present": True},
                                        "lightwalletd": {"valid": True, "marker": True, "present": True}}})
        payload = self.status_json()
        self.assertTrue(payload["container"]["running"])
        self.assertEqual(payload["bootstrap"]["phase"], "download")
        self.assertEqual(payload["components"]["lightwalletd"]["valid"], True)
        text = self.run_cli("status").stdout
        self.assertIn("50%", text)
        self.assertIn("ETA", text)
        self.assertIn("zakura", text)

    def test_status_when_not_installed_is_a_clear_message(self):
        result = self.run_cli("status")
        self.assertEqual(result.returncode, 1)
        self.assertIn("not installed", result.stdout)


class DoctorRepairTests(FakeDockerCase):
    def corrupt_zakura(self):
        self.install()
        self.seed(health="starting",
                  probe={"status": {"phase": "error", "message": "Zakura exited during startup"},
                         "components": {
                             "zakura": {"valid": False, "marker": True, "present": True,
                                        "detail": "database missing or incomplete"},
                             "lightwalletd": {"valid": True, "marker": True, "present": True,
                                              "detail": "database present"}}},
                  logs="ERROR: zakura bootstrap is incomplete; refusing to replace it\n")
        self.run_cli("stop")

    def test_doctor_reports_corruption_without_changing_anything(self):
        self.corrupt_zakura()
        result = self.run_cli("doctor")
        self.assertEqual(result.returncode, 4, result.stdout)
        self.assertIn("zakura database is incomplete", result.stdout)
        self.assertIn("repair", result.stdout)
        self.assertEqual(self.fake().get("deleted", []), [])

    def test_repair_resets_only_the_broken_component(self):
        self.corrupt_zakura()
        result = self.run_cli("repair", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.fake()["deleted"], ["/data/zakura"])
        self.assertIn("zovereign-data", self.fake()["volumes"], "the data volume must survive a repair")
        self.assertIn("zovereign", self.fake()["containers"])

    def test_repair_starts_a_stopped_container_without_deleting_data(self):
        self.install()
        self.run_cli("stop")
        self.seed(probe={"components": {"zakura": {"valid": True, "marker": True},
                                        "lightwalletd": {"valid": True, "marker": True}}})
        result = self.run_cli("repair", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.fake()["deleted"], [])
        self.assertTrue(self.fake()["containers"]["zovereign"]["State"]["Running"])

    def test_repair_dry_run_does_not_delete(self):
        self.corrupt_zakura()
        result = self.run_cli("repair", "--dry-run")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("Dry run", result.stdout)
        self.assertEqual(self.fake().get("deleted", []), [])

    def test_repair_recreates_a_missing_container(self):
        self.install()
        self.seed(containers={})
        self.seed(probe={"components": {"zakura": {"valid": True, "marker": True},
                                        "lightwalletd": {"valid": True, "marker": True}}})
        result = self.run_cli("repair", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("zovereign", self.fake()["containers"])
        self.assertEqual(self.fake()["deleted"], [])


class ReadinessTests(FakeDockerCase):
    def test_install_fails_fast_when_the_bootstrap_reports_an_error(self):
        self.seed(health="unhealthy",
                  probe={"status": {"phase": "error", "updated_at": int(time.time()),
                                    "message": "Insufficient free disk for the archive"}})
        result = self.install("--timeout", "60")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("reported an error", result.stdout)
        self.assertIn("Insufficient free disk", result.stdout)
        self.assertNotIn("[6/6] Ready", result.stdout)
        state = json.loads((self.home / "state.json").read_text())
        self.assertEqual(state["health"], "failed")

    def test_install_reports_a_timeout_without_claiming_success(self):
        self.seed(health="starting",
                  probe={"status": {"phase": "download", "done_bytes": 1, "total_bytes": 200,
                                    "updated_at": int(time.time()), "message": "zakura snapshot 1%"}})
        result = self.install("--timeout", "1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("still running", result.stdout)
        self.assertNotIn("[6/6] Ready", result.stdout)
        self.assertEqual(json.loads((self.home / "state.json").read_text()).get("health"), None)

    def test_doctor_does_not_advise_recreate_when_the_cause_is_disk_space(self):
        self.install()
        self.seed(health="unhealthy",
                  probe={"components": {"zakura": {"valid": True, "marker": True},
                                        "lightwalletd": {"valid": True, "marker": True}}},
                  logs="ERROR: Insufficient free disk for the archive and reserve")
        result = self.run_cli("doctor")
        self.assertEqual(result.returncode, 4, result.stdout)
        self.assertIn("ran out of space", result.stdout)
        self.assertNotIn("Recreate the container", result.stdout)


class NotInstalledTests(FakeDockerCase):
    def test_doctor_says_not_installed_instead_of_offering_a_recreate(self):
        result = self.run_cli("doctor", "--min-free-gb", "0")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("not installed", result.stdout)
        self.assertNotIn("Recreate it from the existing data volume", result.stdout)

    def test_repair_refuses_when_nothing_is_installed(self):
        result = self.run_cli("repair", "-y")
        self.assertEqual(result.returncode, 3, result.stdout)
        self.assertIn("Nothing to repair", result.stdout)
        mutating = [c for c in self.calls() if c[0] in ("run", "rm", "pull", "volume") and "inspect" not in c
                    and "create" not in c]
        self.assertEqual(mutating, [], "repair must not change anything when nothing is installed")

    def test_recreate_never_pulls_an_absent_image(self):
        self.install()
        # The image disappears (pruned), and the container is wedged past repair.
        state = self.fake()
        state["images"] = {}
        state["containers"]["zovereign"]["State"].update({"Running": False, "Status": "exited"})
        state["containers"]["zovereign"]["RestartCount"] = 9
        self.fake_state.write_text(json.dumps(state))
        result = self.run_cli("repair", "-y")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("not available locally", result.stdout)
        self.assertIn("zovereign", self.fake()["containers"],
                      "a failed recreate must leave the existing container in place")
        self.assertFalse(any(call[0] == "pull" for call in self.calls()), "the CLI pulled an image")


class UpdateTests(FakeDockerCase):
    def test_update_reports_when_already_current(self):
        self.install()
        result = self.run_cli("update", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Already up to date", result.stdout)

    def test_update_recreates_on_a_new_digest_and_keeps_the_volume(self):
        self.install()
        self.env["FAKE_DOCKER_PULL_DIGEST"] = "sha256:bbbb2222"
        result = self.run_cli("update", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("update available", result.stdout)
        self.assertIn("nothing was re-downloaded", result.stdout.lower())
        self.assertIn("zovereign-data", self.fake()["volumes"])
        state = json.loads((self.home / "state.json").read_text())
        self.assertEqual(state["digest"], "sha256:bbbb2222")

    def test_update_blocks_on_a_database_major_change(self):
        self.install()
        self.env["FAKE_DOCKER_PULL_DIGEST"] = "sha256:cccc3333"
        self.env["FAKE_DOCKER_PULL_DB_MAJOR"] = "31"
        result = self.run_cli("update", "-y")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("database major version (30 -> 31)", result.stdout)
        self.assertIn("re-download", result.stdout)

    def test_update_refuses_non_interactive_without_yes(self):
        self.install()
        result = self.run_cli("update")
        self.assertEqual(result.returncode, 3, result.stdout)
        self.assertIn("Refusing to update", result.stdout)

    def test_update_flag_is_an_alias(self):
        self.install()
        result = self.run_cli("--update")
        self.assertEqual(result.returncode, 3, result.stdout)
        self.assertIn("Refusing to update", result.stdout)


class ServiceTests(FakeDockerCase):
    def test_service_install_writes_a_unit_that_runs_the_daemon(self):
        result = self.run_cli("service", "install")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        unit = self.launchd / "dev.zovereign.agent.plist"
        if platform.system() == "Darwin":
            self.assertTrue(unit.is_file(), result.stdout)
            text = unit.read_text()
            self.assertIn("daemon", text)
            self.assertIn("RunAtLoad", text)
            self.assertIn(str(CLI), text)
        else:
            text = (self.systemd / "zovereign.service").read_text()
            self.assertIn("ExecStart=", text)

    def test_service_status_without_a_unit(self):
        result = self.run_cli("service", "status")
        self.assertEqual(result.returncode, 0)
        self.assertIn("No boot service installed", result.stdout)


class DaemonTests(FakeDockerCase):
    def test_daemon_reconciles_without_destroying_data(self):
        self.install()
        self.seed(containers={})
        with self.assertRaises(subprocess.TimeoutExpired):
            subprocess.run([sys.executable, str(CLI), "daemon"], env=self.env,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=6)
        log = self.home / "logs" / "zovereign.log"
        self.assertTrue(log.is_file())
        self.assertIn("daemon", log.read_text())
        self.assertIn("zovereign", self.fake()["containers"], "the daemon should recreate a missing container")
        self.assertEqual(self.fake().get("deleted") or [], [])


class UninstallTests(FakeDockerCase):
    def test_uninstall_keeps_the_volume_by_default(self):
        self.install()
        result = self.run_cli("uninstall", "-y")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("zovereign-data", self.fake()["volumes"])
        self.assertNotIn("zovereign", self.fake()["containers"])

    def test_purge_removes_the_volume_only_when_asked(self):
        self.allow_volume_rm = True
        self.install()
        result = self.run_cli("uninstall", "-y", "--purge")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertNotIn("zovereign-data", self.fake()["volumes"])


class DataSafetyTests(FakeDockerCase):
    def test_no_command_can_delete_a_volume_or_run_compose_down(self):
        """Every docker invocation from every flow must avoid destructive patterns."""
        self.install()
        for args in (("status",), ("doctor",), ("repair", "--dry-run"), ("update", "--check"),
                     ("service", "status"), ("start",), ("stop",)):
            self.run_cli(*args)
        forbidden = ("volume rm", "prune", "compose down", "down -v", "rm -rf /data &&")
        for call in self.calls():
            text = " ".join(call)
            for pattern in forbidden:
                self.assertNotIn(pattern, text, "destructive call: %s" % text)
            if call[:1] == ["run"] and "--rm" in call:
                self.assertIn("--pull=never", call,
                              "a helper container must never pull an image implicitly: %s" % text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
