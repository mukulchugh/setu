#!/usr/bin/env python3
"""Real CLI processes: live shrink, expansion, old high slots, queued policy reload.
Usage: python3 crates/setu/e2e/heavy-resize-e2e.py /absolute/path/to/setu
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

binary = str(Path(sys.argv[1]).resolve())
jobs = []


def until(predicate, seconds=8):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise AssertionError("condition did not become true")


with tempfile.TemporaryDirectory(prefix="setu-resize-") as tmp:
    root = Path(tmp)
    env = dict(os.environ, HOME=str(root / "user"), SETU_HOME=str(root / "home"), SETU_TEST_PRESSURE="1")
    # Start outside any heavy job, even when run from inside one (an older Setu's marker names no slots directory).
    env.pop("SETU_HEAVY", None)
    config = root / "home/config/config.toml"
    config.parent.mkdir(parents=True)

    def policy(slots, wait="30s"):
        new = config.with_suffix(".new")
        new.write_text(f'[heavy]\nslots = {slots}\nwait_max = "{wait}"\n')
        new.replace(config)

    def start(name, pressure="1"):
        log = (root / f"{name}.err").open("w")
        p = subprocess.Popen([binary, "heavy", "--", "sh", "-c", 'echo ready > "$1"; exec sleep 60', "sh", str(root / name)], env=dict(env, SETU_TEST_PRESSURE=pressure), stderr=log)
        log.close()
        jobs.append(p)
        return p

    def stop(p):
        if p.poll() is None:
            p.terminate()
        p.wait(timeout=4)

    try:
        policy(2)
        low = start("low")
        until(lambda: (root / "low").exists())
        high = start("high")
        until(lambda: (root / "high").exists())
        policy(1)
        stop(low)
        status = json.loads(subprocess.check_output([binary, "heavy", "--json"], env=env))
        assert len(status["running"]) == 1 and status["running"][0]["slot"] == 1, status
        queued = start("queued")
        until(lambda: "all heavy slots are busy (1)" in (root / "queued.err").read_text())
        assert not (root / "queued").exists(), "old high slot must count after shrink"
        policy(2)
        until(lambda: (root / "queued").exists())
        print("PASS: existing waiter honors expansion and old high slot is visible after shrink")
        stop(queued)

        # Waiter loads slots=2, then must notice a shrink before the holder releases.
        unknown = start("unknown", pressure="0")
        until(lambda: "memory pressure is unknown" in (root / "unknown.err").read_text())
        policy(1)
        until(lambda: "all heavy slots are busy (1)" in (root / "unknown.err").read_text())
        assert not (root / "unknown").exists()
        stop(high)
        until(lambda: (root / "unknown").exists())
        print("PASS: queued waiter honors shrink; unknown pressure blocks concurrency but permits lone work")

        # A changed timeout applies to a job that was already waiting.
        waiter = start("timeout")
        until(lambda: "waiting:" in (root / "timeout.err").read_text())
        policy(1, "1s")
        until(lambda: waiter.poll() is not None)
        assert waiter.returncode != 0
        assert "waited 1s" in (root / "timeout.err").read_text()
        print("PASS: existing waiter honors changed wait_max")
    finally:
        for job in jobs:
            stop(job)
print("ALL OK")
