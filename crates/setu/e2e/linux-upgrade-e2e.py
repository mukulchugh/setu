#!/usr/bin/env python3
"""Legacy default Linux HOME upgrade, real CLI and daemon, disposable repositories only.
Usage: python3 crates/setu/e2e/linux-upgrade-e2e.py /path/to/1f18467-setu /path/to/candidate-setu
Verifies state, project config, local secret layers and historic logs stay accessible, including
when XDG_CONFIG_HOME is set (the baseline ignored it). No real HOME, Mac or deployment is touched.
"""
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

baseline, candidate = (str(Path(p).resolve()) for p in sys.argv[1:3])
reserved = {22, 8000, 8001, 8080, 8081, 8082, 8083, 8085, 9222, 31460, 50002}


def port():
    while True:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            p = probe.getsockname()[1]
        if p not in reserved:
            return p


receipts = []
for xdg in (False, True):
    with tempfile.TemporaryDirectory(prefix="setu-upgrade-e2e-") as tmp:
        root = Path(tmp)
        user = root / "user"
        cfg = user / ".config/setu"
        (cfg / "projects").mkdir(parents=True)
        env = dict(os.environ, HOME=str(user), GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
        for key in ("SETU_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME"):
            env.pop(key, None)
        if xdg:
            env["XDG_CONFIG_HOME"] = str(root / "xdg")
        (cfg / "config.toml").write_text(f'proxy_port={port()}\ndns_port={port()}\nstop_runs_on_exit=true\n[update]\nauto=false\n')

        def command(binary, *args):
            p = subprocess.run([binary, *args], env=env, capture_output=True, text=True, timeout=20)
            assert p.returncode == 0, (Path(binary).name, args[:3], p.stderr)
            return p.stdout

        def git(*args, cwd=root):
            p = subprocess.run(["git", "-c", "user.name=Cloud Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0", *args], cwd=cwd, env=env, capture_output=True, text=True)
            assert p.returncode == 0, p.stderr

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
        main = root / "app/main"
        git("-C", str(repo), "worktree", "add", "-q", str(main), "main")
        project = cfg / "projects/app.toml"
        project.write_text(f'project="app"\nrepo={json.dumps(str(repo))}\ndomain="app.localhost"\npreset=[]\n[worktree]\nmin_free="1MiB"\n[[setup.step]]\nname="proof"\nrun="printf legacy-visible"\n')
        daemon = None
        log = (root / "daemon.log").open("a")

        def start(binary):
            global daemon
            daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=log, stderr=log)
            until = time.monotonic() + 12
            while time.monotonic() < until:
                p = subprocess.run([binary, "ls", "--json"], env=env, capture_output=True, text=True, timeout=5)
                if p.returncode == 0:
                    return
                if daemon.poll() is not None:
                    raise AssertionError("fixture daemon exited before socket readiness")
                time.sleep(0.05)
            raise AssertionError("fixture daemon startup timeout")

        def stop():
            if daemon is not None:
                if daemon.poll() is None:
                    daemon.terminate()
                daemon.wait(timeout=15)

        try:
            start(baseline)
            command(baseline, "new", "app", "feat/log")
            command(baseline, "env", "set", "project", "app", "API_TOKEN=synthetic-upgrade-canary", "--secret")
            assert "legacy-visible" in command(baseline, "logs", "app/feat-log")
            secret_file = cfg / "env/app.secrets.toml"
            secret_hash = hashlib.sha256(secret_file.read_bytes()).hexdigest()
            project_hash = hashlib.sha256(project.read_bytes()).hexdigest()
            stop()
            legacy_db = user / "Library/Application Support/Setu/setu.db"
            legacy_log = user / "Library/Logs/Setu/app/feat-log/setup.log"
            assert legacy_db.exists() and legacy_log.exists()
            assert command(candidate, "path", "app").strip() == str(main)
            start(candidate)
            rows = json.loads(command(candidate, "ls", "--json"))
            assert any(row["run"] == "app/feat-log" for row in rows)
            assert "legacy-visible" in command(candidate, "logs", "app/feat-log")
            values = command(candidate, "env", "ls", "project", "app")
            assert "API_TOKEN" in values and "[secret]" in values and "synthetic-upgrade-canary" not in values
            assert hashlib.sha256(secret_file.read_bytes()).hexdigest() == secret_hash
            assert hashlib.sha256(project.read_bytes()).hexdigest() == project_hash
            assert legacy_db.exists() and legacy_log.exists()
            receipts.append({"XDG_CONFIG_HOME_set": xdg, "project_path": "preserved", "registered_run": "preserved", "historic_logs": "accessible", "secret_layer": "accessible and unchanged", "project_config": "unchanged"})
            print(f"PASS: real legacy HOME state/config/env/logs preserved; XDG_CONFIG_HOME set={xdg}", flush=True)
        finally:
            stop()
            log.close()
print(json.dumps(receipts, indent=2))
print("ALL OK")
