#!/usr/bin/env python3
"""Isolated macOS QA. Use this launcher for BOTH game and Cargo jobs.
No arguments runs the dev client. Use 'build', 'test' or 'protocol'/'world'/'ui' for Cargo jobs.
Direct Cargo calls bypass this coordination. No normal game settings are changed.
"""
import fcntl
import hashlib
import os
from pathlib import Path
import sys
import time


def reserve_client(target):
    """Serialize one account and bound concurrent QA processes, including teardown.

    Leave memory headroom for map transitions and teardown. Set BENILLA_QA_CLIENTS
    consistently for a different host or a larger coordinated test.
    """
    limit = int(os.environ.get("BENILLA_QA_CLIENTS", "3"))
    if limit < 1:
        sys.exit("BENILLA_QA_CLIENTS must be positive")
    account = os.environ.get("BENILLA_TBC_USER", "").strip().casefold()
    locks = []
    if account:
        key = hashlib.sha256(account.encode()).hexdigest()
        guard = (target / (".qa-login-" + key)).open("a")
        fcntl.flock(guard, fcntl.LOCK_EX)
        locks.append(guard)
    while True:
        for index in range(limit):
            slot = (target / f".qa-client-{index}").open("a")
            try:
                fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                slot.close()
                continue
            locks.append(slot)
            for handle in locks:
                os.set_inheritable(handle.fileno(), True)
            return locks
        time.sleep(0.1)


def shared_seconds():
    # On macOS Python 3.9, time.monotonic() has a per-process origin.
    # A launch timestamp must be comparable across independent interpreters.
    return time.clock_gettime(time.CLOCK_MONOTONIC)


def pace_launch(target):
    """Space out isolated client starts without touching video options or normal launches.

    BENILLA_QA_START_INTERVAL is a minimum number of seconds between starts.
    Leave it unset for tests of simultaneous login or short party invite windows.
    """
    try:
        interval = float(os.environ.get("BENILLA_QA_START_INTERVAL", "0"))
    except ValueError:
        sys.exit("BENILLA_QA_START_INTERVAL must be a number of seconds")
    if not 0 <= interval < float("inf"):
        sys.exit("BENILLA_QA_START_INTERVAL must be finite and nonnegative")
    if not interval:
        return
    with (target / ".qa-start-time").open("a+") as stamp:
        fcntl.flock(stamp, fcntl.LOCK_EX)
        stamp.seek(0)
        try:
            elapsed = shared_seconds() - float(stamp.read())
        except ValueError:
            elapsed = interval
        # Ignore timestamps from an earlier boot.
        if 0 <= elapsed < interval:
            time.sleep(interval - elapsed)
        stamp.seek(0)
        stamp.truncate()
        stamp.write(str(shared_seconds()))
        stamp.flush()


def configure_load_probe(env):
    """Avoid suspending background QA clients while measuring frame time."""
    if not env.get("WOW_PROBE_LUA"):
        return
    slots = int(env.get("BENILLA_QA_CLIENTS", "3"))
    if slots < 5:
        if slots > 1 and env.get("WOW_BG") == "1":
            env.setdefault("WOW_STALL_SAMPLE", "heartbeat")
        return
    # The lock serializes samples but still allows back-to-back thread
    # suspension across clients. Keep watchdog and frame diagnostics running.
    env.setdefault("WOW_STALL_SAMPLE", "heartbeat")
    if slots >= 10:
        env.setdefault("BENILLA_QA_PROBE_FPS", "12")
    elif env.get("WOW_BG") == "1":
        # Background probes bypass maxFPSBk. Give simultaneous map transfers
        # headroom and opt into the client's macOS timer activity. An explicit
        # zero still requests an uncapped measurement.
        env.setdefault("BENILLA_QA_PROBE_FPS", "24")
    print(f"QA load probe fps={env.get('BENILLA_QA_PROBE_FPS', 'unchanged')} "
          f"stall_sample={env['WOW_STALL_SAMPLE']}", file=sys.stderr, flush=True)


def main():
    root = Path(__file__).resolve().parents[1]
    op, *args = sys.argv[1:] or ["play"]
    if op == "play" and not args:
        # QA never inherits a different realm from a shared-engine session.
        # Let the client supply its standard port for an interactive run.
        os.environ.pop("WOW_HOST", None)
        for name in ("BENILLA_TBC_AUTH_PORT", "BENILLA_TBC_WORLD_PORT"):
            port = os.environ.get(name)
            if port is not None and not (len(port) <= 5 and port.isascii() and port.isdecimal()
                                         and 0 < int(port) <= 65535):
                sys.exit(f"{name} must be a decimal port in 1..65535")
        auth = os.environ.get("BENILLA_TBC_AUTH_PORT")
        if auth is not None:
            os.environ["WOW_HOST"] = f"127.0.0.1:{auth}"
        elif "BENILLA_TBC_CHARACTER" in os.environ:
            sys.exit("Set BENILLA_TBC_AUTH_PORT explicitly for QA auto-login")
        # Keep isolated clients silent without touching the user's game settings.
        if os.environ.get("BENILLA_QA_AUDIO") != "1":
            os.environ["WOW_NOSOUND"] = "1"
        cmd = [str(root / "target/debug/benilla")]
    elif op == "build" and not args:
        cmd = ["cargo", "build", "--offline", "-j2", "-p", "benilla", "--features", "dev"]
    elif op == "formats":
        cmd = ["cargo", "test", "--offline", "-j2", "-p", "benilla-formats",
               "--lib", "--", *args]
    elif op == "ui":
        cmd = ["cargo", "test", "--offline", "-j2", "-p", "benilla-ui",
               "-p", "benilla-app", "--features", "dev", "--lib", "--", *args]
    elif op == "world":
        # Unify features with the client to reuse its Bevy and Metal dependencies.
        cmd = ["cargo", "test", "--offline", "-j2", "-p", "benilla-world",
               "-p", "benilla-app", "--features", "dev", "--lib", "--", *args]
    elif op == "protocol":
        cmd = ["cargo", "test", "--offline", "-j2", "-p", "benilla-protocol",
               "--lib", "--", *args]
    elif op == "test":
        cmd = ["cargo", "test", "--offline", "-j2", "-p", "benilla-app",
               "--features", "dev", "--lib", "--", *args]
    else:
        sys.exit("Usage: qa-macos.py [play | build | formats [filters...] | ui [filters...] | world [filters...] | protocol [filters...] | test [filters...]]")
    if op != "play":
        os.chdir(root)
    target = root / "target"
    target.mkdir(exist_ok=True)
    # Inherit the lock across exec, including exits on crash or signal.
    with (target / ".qa-macos.lock").open("a") as lock:
        started = time.monotonic()
        print(f"QA {op} requested {time.time():.3f}", file=sys.stderr, flush=True)
        if op == "play":
            # Keep these descriptors alive across exec, just like the build lock.
            _client_locks = reserve_client(target)
            configure_load_probe(os.environ)
            # All QA homes in this checkout share a single diagnostic sampler.
            os.environ["BENILLA_QA_SAMPLE_LOCK"] = str(target / ".qa-sample.lock")
            # Darwin can wake only one sleeping reader after an exclusive lock.
            # Retry shared acquisition so teammates can enter in the same window.
            while True:
                try:
                    fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    time.sleep(0.05)
        else:
            fcntl.flock(lock, fcntl.LOCK_EX)
        if op == "play":
            pace_launch(target)
        os.set_inheritable(lock.fileno(), True)
        print(f"QA {op} started {time.time():.3f} waited {time.monotonic()-started:.3f}s",
              file=sys.stderr, flush=True)
        os.execvp(cmd[0], cmd)


if __name__ == "__main__":
    main()
