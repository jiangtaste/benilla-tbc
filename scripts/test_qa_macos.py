"""Exercise macOS QA locking without a server, game data or a Rust build."""
import fcntl
import os
from pathlib import Path
import select
import shutil
import subprocess
import runpy
import sys
import tempfile
import time
import unittest
from unittest.mock import patch


class LauncherTest(unittest.TestCase):
    def test_large_automated_probe_defaults_and_overrides(self):
        configure = runpy.run_path(str(Path(__file__).with_name("qa-macos.py")))["configure_load_probe"]
        for env in ({}, {"BENILLA_QA_CLIENTS": "10"}, {"WOW_PROBE_LUA": "x"},
                    {"BENILLA_QA_CLIENTS": "4", "WOW_PROBE_LUA": "x"},
                    {"BENILLA_QA_CLIENTS": "5"}):
            original = env.copy()
            configure(env)
            self.assertEqual(original, env)
        for slots in ("5", "9"):
            env = {"BENILLA_QA_CLIENTS": slots, "WOW_PROBE_LUA": "x"}
            configure(env)
            self.assertEqual(env["WOW_STALL_SAMPLE"], "heartbeat")
            self.assertNotIn("BENILLA_QA_PROBE_FPS", env)
            env.update(WOW_STALL_SAMPLE="force", BENILLA_QA_PROBE_FPS="24")
            configure(env)
            self.assertEqual(env["WOW_STALL_SAMPLE"], "force")
            self.assertEqual(env["BENILLA_QA_PROBE_FPS"], "24")
        env = {"BENILLA_QA_CLIENTS": "10", "WOW_PROBE_LUA": "x"}
        configure(env)
        self.assertEqual(env["BENILLA_QA_PROBE_FPS"], "12")
        self.assertEqual(env["WOW_STALL_SAMPLE"], "heartbeat")
        env.update(BENILLA_QA_PROBE_FPS="0", WOW_STALL_SAMPLE="force")
        configure(env)
        self.assertEqual(env["BENILLA_QA_PROBE_FPS"], "0")
        self.assertEqual(env["WOW_STALL_SAMPLE"], "force")

    def test_small_background_probe_avoids_self_sampling(self):
        configure = runpy.run_path(str(Path(__file__).with_name("qa-macos.py")))["configure_load_probe"]
        for slots in ("1", "2", "3", "4"):
            env = {"BENILLA_QA_CLIENTS": slots, "WOW_BG": "1", "WOW_PROBE_LUA": "x"}
            configure(env)
            self.assertEqual(env.get("WOW_STALL_SAMPLE"), None if slots == "1" else "heartbeat")
            self.assertNotIn("BENILLA_QA_PROBE_FPS", env)
            env["WOW_STALL_SAMPLE"] = "force"
            configure(env)
            self.assertEqual(env["WOW_STALL_SAMPLE"], "force")

    def test_only_background_load_probes_get_the_medium_budget(self):
        configure = runpy.run_path(str(Path(__file__).with_name("qa-macos.py")))["configure_load_probe"]
        for slots, expected in (("4", None), ("5", "24"), ("9", "24"), ("10", "12")):
            env = {"BENILLA_QA_CLIENTS": slots, "WOW_BG": "1", "WOW_PROBE_LUA": "x"}
            configure(env)
            self.assertEqual(env.get("BENILLA_QA_PROBE_FPS"), expected)
            for explicit in ("0", "17"):
                env["BENILLA_QA_PROBE_FPS"] = explicit
                configure(env)
                self.assertEqual(env["BENILLA_QA_PROBE_FPS"], explicit)
        for extra in ({"WOW_BG": "1"}, {"WOW_BG": "0", "WOW_PROBE_LUA": "x"}):
            env = dict(extra, BENILLA_QA_CLIENTS="5")
            configure(env)
            self.assertNotIn("BENILLA_QA_PROBE_FPS", env)

    def test_launch_spacing_is_opt_in_and_uses_a_shared_clock(self):
        launch = runpy.run_path(str(Path(__file__).with_name("qa-macos.py")))
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, {}, clear=True):
            root = Path(temp)
            stamp = root / ".qa-start-time"
            pace = launch["pace_launch"]
            pace(root)
            self.assertFalse(stamp.exists())
            os.environ["BENILLA_QA_START_INTERVAL"] = "3"
            with patch("time.clock_gettime", side_effect=[10, 10, 11, 13]), patch("time.sleep") as sleep:
                pace(root)
                self.assertEqual(float(stamp.read_text()), 10)
                pace(root)
                sleep.assert_called_once_with(2)
                self.assertEqual(float(stamp.read_text()), 13)
            # An earlier boot can have a larger monotonic timestamp.
            with patch("time.clock_gettime", return_value=1), patch("time.sleep") as sleep:
                pace(root)
                sleep.assert_not_called()
                self.assertEqual(float(stamp.read_text()), 1)

    def test_launch_timestamp_uses_the_same_clock_in_another_process(self):
        script = Path(__file__).with_name("qa-macos.py")
        child = (
            "import pathlib, runpy, sys, time; "
            "time.monotonic = lambda: 0.01; "
            "runpy.run_path(sys.argv[1])['pace_launch'](pathlib.Path(sys.argv[2]))"
        )
        with tempfile.TemporaryDirectory() as temp:
            start = time.clock_gettime(time.CLOCK_MONOTONIC)
            subprocess.run(
                [sys.executable, "-c", child, str(script), temp],
                env=dict(os.environ, BENILLA_QA_START_INTERVAL="0.25"),
                check=True, timeout=5,
            )
            end = time.clock_gettime(time.CLOCK_MONOTONIC)
            saved = float((Path(temp) / ".qa-start-time").read_text())
            self.assertLessEqual(start, saved)
            self.assertLessEqual(saved, end)

    def test_invalid_launch_spacing_is_rejected(self):
        launch = runpy.run_path(str(Path(__file__).with_name("qa-macos.py")))
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ):
            for value in ("-1", "nan", "infinity", "abc"):
                os.environ["BENILLA_QA_START_INTERVAL"] = value
                with self.assertRaises(SystemExit):
                    launch["pace_launch"](Path(temp))

    def test_play_keeps_interactive_login_on_the_isolated_port(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            script = shutil.copy2(Path(__file__).with_name("qa-macos.py"), root / "scripts")
            stub = root / "target/debug/benilla"
            stub.parent.mkdir(parents=True)
            stub.write_text('#!/bin/sh\necho "$WOW_HOST|$BENILLA_TBC_WORLD_PORT"\n')
            stub.chmod(0o755)

            def play(**ports):
                env = dict(PATH=os.environ["PATH"], WOW_HOST="127.0.0.1:41000", **ports)
                return subprocess.run([script, "play"], env=env, capture_output=True,
                                      text=True, timeout=5)

            default = play()
            self.assertEqual(default.returncode, 0, default.stderr)
            self.assertEqual(default.stdout.strip(), "|")
            for port in ("3724", "41001"):
                job = play(BENILLA_TBC_AUTH_PORT=port, BENILLA_TBC_WORLD_PORT="41002")
                self.assertEqual(job.returncode, 0, job.stderr)
                self.assertEqual(job.stdout.strip(), f"127.0.0.1:{port}|41002")
            for name in ("BENILLA_TBC_AUTH_PORT", "BENILLA_TBC_WORLD_PORT"):
                for port in ("", "0", "65536", "-1", "bad"):
                    job = play(**{name: port})
                    self.assertNotEqual(job.returncode, 0)
                    self.assertIn(name, job.stderr)
                    self.assertFalse(job.stdout)
            job = play(BENILLA_TBC_CHARACTER="Testchar")
            self.assertNotEqual(job.returncode, 0)
            self.assertIn("BENILLA_TBC_AUTH_PORT", job.stderr)

    def test_account_waiters_do_not_take_slots(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            script = shutil.copy2(Path(__file__).with_name("qa-macos.py"), root / "scripts")
            stub = root / "target/debug/benilla"
            stub.parent.mkdir(parents=True)
            stub.write_text("#!/bin/sh\necho ready\nread signal || exit 0\n")
            stub.chmod(0o755)
            jobs = []

            def start(user):
                job = subprocess.Popen(
                    [script], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE, text=True,
                    env=dict(os.environ, BENILLA_TBC_AUTH_PORT="41001",
                             BENILLA_TBC_USER=user, BENILLA_QA_CLIENTS="2"),
                )
                jobs.append(job)
                self.assertIn("QA play requested", job.stderr.readline())
                return job

            def ready(job):
                self.assertTrue(select.select([job.stdout], [], [], 3)[0])
                self.assertEqual(job.stdout.readline(), "ready\n")

            try:
                first = start("Alpha")
                ready(first)
                duplicate = start("ALPHA")
                self.assertFalse(select.select([duplicate.stdout], [], [], 0.2)[0])
                second = start("Beta")
                ready(second)
                third = start("Gamma")
                self.assertFalse(select.select([third.stdout], [], [], 0.2)[0])
                second.communicate(timeout=3)
                ready(third)
                first.communicate(timeout=3)
                ready(duplicate)
                for job in (duplicate, third):
                    job.communicate(timeout=3)
                self.assertTrue(all(job.returncode == 0 for job in jobs))
            finally:
                for job in jobs:
                    if job.poll() is None:
                        job.kill()
                        job.communicate()

    def test_shared_launch_after_build(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            script = shutil.copy2(Path(__file__).with_name("qa-macos.py"), root / "scripts")
            target = root / "target"
            (target / "debug").mkdir(parents=True)
            stub = target / "debug/benilla"
            # Keep all readers alive until the test closes their stdin.
            stub.write_text("#!/bin/sh\necho ready\nread signal || exit 0\n")
            stub.chmod(0o755)
            jobs = []
            try:
                with (target / ".qa-macos.lock").open("a") as writer:
                    fcntl.flock(writer, fcntl.LOCK_EX)
                    for index in range(4):
                        jobs.append(subprocess.Popen(
                            [script], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True,
                            env=dict(os.environ, BENILLA_TBC_AUTH_PORT="41001",
                                     BENILLA_TBC_USER=f"client{index}", BENILLA_QA_CLIENTS="4"),
                        ))
                    for job in jobs:
                        self.assertIn("QA play requested", job.stderr.readline())
                    self.assertFalse(select.select([j.stdout for j in jobs], [], [], 0.2)[0])
                    self.assertTrue(all(job.poll() is None for job in jobs))
                    fcntl.flock(writer, fcntl.LOCK_UN)
                    for job in jobs:
                        self.assertTrue(select.select([job.stdout], [], [], 3)[0])
                        self.assertEqual(job.stdout.readline(), "ready\n")
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    for job in jobs:
                        job.communicate(timeout=3)
                        self.assertEqual(job.returncode, 0)
                    fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            finally:
                for job in jobs:
                    if job.poll() is None:
                        job.kill()
                        job.communicate()


if __name__ == "__main__":
    unittest.main()
