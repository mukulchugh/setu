#!/usr/bin/env python3
"""Real CLI/daemon, disposable repo: lossless append follow and fail-closed redaction.
Usage: python3 crates/setu/e2e/log-follow-e2e.py /absolute/path/to/setu
Rotation/truncation is explicitly reported; overwritten generations are not recoverable.
"""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

binary = str(Path(sys.argv[1]).resolve())
reserved = {22, 8000, 8001, 8080, 8081, 8082, 8083, 8085, 9222, 31460, 50002}


def until(predicate, seconds=12):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise AssertionError("follow condition timed out")


def port():
    while True:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            found = probe.getsockname()[1]
        if found not in reserved:
            return found


with tempfile.TemporaryDirectory(prefix="setu-follow-e2e-") as tmp:
    root = Path(tmp)
    home = root / "setu"
    env = dict(os.environ, HOME=str(root / "user"), SETU_HOME=str(home), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    daemon = None
    follower = None

    def command(*args, cwd=None):
        result = subprocess.run(args, env=env, cwd=cwd, capture_output=True, text=True, timeout=25)
        assert result.returncode == 0, (args[:3], result.stderr)
        return result.stdout

    def git(*args, cwd=None):
        return command("git", "-c", "user.name=Cloud Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0", *args, cwd=cwd)

    def api(**request):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            client.connect(str(home / "state/d.sock"))
            client.sendall((json.dumps(request) + "\n").encode())
            with client.makefile() as stream:
                return json.loads(stream.readline())

    cfg = home / "config"
    (cfg / "projects").mkdir(parents=True)
    (cfg / "config.toml").write_text(f'proxy_port={port()}\ndns_port={port()}\nstop_runs_on_exit=true\n[update]\nauto=false\n')
    seed = root / "seed"
    seed.mkdir()
    git("init", "-q", "-b", "main", cwd=seed)
    (seed / "README").write_text("fixture\n")
    git("add", ".", cwd=seed)
    git("commit", "-qm", "initial", cwd=seed)
    git("clone", "-q", "--bare", str(seed), str(root / "origin.git"))
    repo = root / "app.git"
    git("clone", "-q", "--bare", str(root / "origin.git"), str(repo))
    git("-C", str(repo), "config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
    git("-C", str(repo), "fetch", "-q", "origin")
    git("-C", str(repo), "worktree", "add", "-q", str(root / "app/main"), "main")
    (cfg / "projects/app.toml").write_text(f'project="app"\nrepo={json.dumps(str(repo))}\ndomain="app.localhost"\npreset=[]\n[worktree]\nmin_free="1MiB"\n[[setup.step]]\nname="fixture"\nrun="true"\n')
    daemon_log = (root / "daemon.log").open("w")
    try:
        daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=daemon_log, stderr=daemon_log)
        until(lambda: (home / "state/d.sock").exists())
        command(binary, "new", "app", "feat/log")
        command(binary, "env", "set", "project", "app", "API_TOKEN=SECRET-STREAM-CANARY", "--secret")
        path = home / "logs/app/feat-log/web.log"
        path.write_text("same\n" * 100)
        output = root / "follow.out"
        errors = root / "follow.err"
        with output.open("w") as stdout, errors.open("w") as stderr:
            follower = subprocess.Popen([binary, "logs", "app/feat-log", "web", "-f"], env=env, stdout=stdout, stderr=stderr)
        until(lambda: output.read_text().count("same\n") == 100)
        with path.open("a") as log:
            log.write("same\n")
        until(lambda: output.read_text().count("same\n") == 101)
        with path.open("a") as log:
            for i in range(50_000):
                log.write(f"burst-{i:05}\n")
        until(lambda: "burst-49999\n" in output.read_text())
        assert sum(line.startswith("burst-") for line in output.read_text().splitlines()) == 50_000
        print("PASS: repeated lines and bursts beyond one bounded reply are delivered exactly once")

        with path.open("a") as log:
            log.write("SECRET-")
        time.sleep(0.8)
        assert "SECRET-" not in output.read_text(), "incomplete line must be withheld"
        with path.open("a") as log:
            log.write("STREAM-CANARY\n")
        until(lambda: "[redacted:API_TOKEN]\n" in output.read_text())
        assert "SECRET-STREAM-CANARY" not in output.read_text()
        command(binary, "env", "unset", "project", "app", "API_TOKEN")
        with path.open("a") as log:
            log.write("SECRET-STREAM-CANARY\n")
        until(lambda: output.read_text().count("[redacted:API_TOKEN]\n") >= 2)
        print("PASS: partial lines are withheld; current and removed historical secrets stay redacted")

        response = api(cmd="logs.follow", run="app/feat-log", proc="web")
        assert response["ok"], response
        cursor = response["data"]["cursor"]
        cursor["files"]["web"]["offset"] = 1
        bad = api(cmd="logs.follow", run="app/feat-log", proc="web", cursor=cursor)
        assert not bad["ok"] and "line boundary" in bad["error"]
        path.write_text("")
        until(lambda: "truncated" in errors.read_text())
        path.write_text("after-truncation\n")
        until(lambda: "after-truncation\n" in output.read_text())
        print("PASS: forged mid-line cursor is rejected and truncation is explicitly reported")

        (cfg / "env/app.secrets.toml").write_text("TOKEN = invalid-secret-TOML\n")
        with path.open("a") as log:
            log.write("SECRET-STREAM-CANARY\n")
        until(lambda: follower.poll() is not None)
        assert follower.returncode != 0
        assert "could not be read" in errors.read_text()
        assert "SECRET-STREAM-CANARY" not in output.read_text()
        print("PASS: unreadable redaction evidence ends follow without raw fallback")
    finally:
        if follower is not None:
            if follower.poll() is None:
                follower.terminate()
            follower.wait(timeout=5)
        if daemon is not None:
            if daemon.poll() is None:
                daemon.terminate()
            daemon.wait(timeout=15)
        daemon_log.close()
print("ALL OK")
