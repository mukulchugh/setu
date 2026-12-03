#!/usr/bin/env python3
"""Clean HOME: two unrelated projects, ignored metadata, bounded scan and restart resume.
This tests existing host-local TOML registration, not the proposed portable manifest.
Usage: python3 crates/setu/e2e/cloud-projects-e2e.py /absolute/path/to/setu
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
with tempfile.TemporaryDirectory(prefix="setu-projects-") as tmp:
    root = Path(tmp)
    home = root / "home"
    env = dict(os.environ, HOME=str(root / "user"), SETU_HOME=str(home), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    (root / "user").mkdir()
    (home / "config/projects").mkdir(parents=True)

    def run(*args, cwd=None):
        p = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=30)
        assert p.returncode == 0, (args, p.stdout, p.stderr)
        return p.stdout

    def git(*args, cwd=None):
        return run("git", "-c", "user.name=Cloud Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0", *args, cwd=cwd)

    def api(cmd):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            client.connect(str(home / "state/d.sock"))
            client.sendall((json.dumps({"cmd": cmd}) + "\n").encode())
            with client.makefile() as stream:
                reply = json.loads(stream.readline())
        assert reply["ok"], reply
        return reply["data"]

    def free_port():
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            return probe.getsockname()[1]

    config = home / "config/config.toml"
    config.write_text(f'proxy_port = {free_port()}\ndns_port = {free_port()}\n[auto_remove]\nenabled = true\n[update]\nauto = false\n')
    daemon = None
    log = (root / "daemon.log").open("a")

    def start_daemon():
        global daemon
        daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=log, stderr=log)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                api("ping")
                return
            except (OSError, AssertionError, ValueError):
                time.sleep(0.05)
        raise AssertionError((root / "daemon.log").read_text())

    def stop_daemon():
        if daemon is not None and daemon.poll() is None:
            daemon.terminate()
            daemon.wait(timeout=10)

    try:
        start_daemon()
        assert json.loads(run(binary, "ls", "--json")) == []
        stop_daemon()
        for project in ["alpha", "beta"]:
            seed = root / f"{project}-seed"
            seed.mkdir()
            git("init", "-q", "-b", "main", cwd=seed)
            (seed / "README.md").write_text(project)
            (seed / ".setu.json").write_text(json.dumps({"managedBy": "test", "install": f"touch {root / 'unexpected-execution'}", "procs": {"wrong": "false"}}))
            git("add", ".", cwd=seed)
            git("commit", "-qm", "initial", cwd=seed)
            origin = root / f"{project}-origin.git"
            repo = root / f"{project}.git"
            git("clone", "-q", "--bare", str(seed), str(origin))
            git("clone", "-q", "--bare", str(origin), str(repo))
            git("-C", str(repo), "config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
            git("-C", str(repo), "fetch", "-q", "origin")
            git("-C", str(repo), "worktree", "add", "-q", str(root / project / "main"), "main")
            (home / f"config/projects/{project}.toml").write_text(f'project = "{project}"\nrepo = {json.dumps(str(repo))}\ndomain = "{project}.local"\npreset = []\n[worktree]\nmin_free = "1MiB"\n[[setup.step]]\nname = "proof"\nrun = "printf {project} > .setup-proof"\n')
        start_daemon()
        for project in ["alpha", "beta"]:
            run(binary, "new", project, "feat/example")
            path = Path(run(binary, "path", project, "feat/example").strip())
            assert (path / ".setup-proof").read_text() == project
        listing = json.loads(run(binary, "ls", "--json"))
        assert {r["run"].split("/")[0] for r in listing} == {"alpha", "beta"}, listing
        assert not (root / "unexpected-execution").exists(), ".setu.json must not execute commands"
        print("PASS: unrelated repositories use separate local runtime config; checked-in metadata is inert")

        for i in range(34):
            run(binary, "new", "alpha", f"scan/{i:02}")
        total = len(api("ls"))
        assert total > 32, total
        first = api("autoremove")
        assert first["scan"]["scanned"] == 32 and first["scan"]["remaining"] == total - 32, first
        assert first["scan"]["cursor"], first
        stop_daemon()
        start_daemon()
        second = api("autoremove")
        assert second["scan"]["scanned"] == total - 32 and second["scan"]["remaining"] == 0, second
        assert second["scan"]["cursor"] is None, second
        output = run(binary, "autoremove", "--dry-run")
        assert "scan: 32 visited" in output and "nothing was removed or recorded" in output, output
        assert len(api("ls")) == total
        print(f"PASS: {total} registered runs scanned in bounded batches; cursor survives daemon restart; CLI reports progress")

        # Synthetic stopped worktrees can exercise guarded removal without OS-native servers.
        # Keep the example worktrees dirty, and clean only the scan fixtures we created.
        for i in range(34):
            path = Path(run(binary, "path", "alpha", f"scan/{i:02}").strip())
            (path / ".setup-proof").unlink()
        unpushed = Path(run(binary, "path", "alpha", "scan/31").strip())
        (unpushed / "local-work.txt").write_text("must survive\n")
        git("add", "local-work.txt", cwd=unpushed)
        git("commit", "-qm", "unpushed fixture", cwd=unpushed)
        run(binary, "pin", "alpha/scan-33")
        run(binary, "claim", "alpha/scan-32", "--as", "cloud-test-agent")
        config.write_text(config.read_text().replace('[auto_remove]\nenabled = true', '[auto_remove]\nenabled = true\nmerged_after = "0s"\nidle_after = "0s"\ngrace = "0s"\ndaily_cap = 1'))
        # First finish the current pass, then visit all runs to establish candidacy.
        for _ in range(6):
            report = api("autoremove")
            if report["removed_today"]:
                break
        assert report["removed_today"] == 1 and report["scan"]["capped"], report
        assert len(api("ls")) == total - 1
        capped = api("autoremove")
        assert capped["scan"]["scanned"] == 0 and capped["scan"]["capped"], capped
        assert capped["removed_today"] == 1 and not capped["decisions"], capped
        assert len(api("ls")) == total - 1
        for name in ["feat/example", "scan/31", "scan/32", "scan/33"]:
            assert Path(run(binary, "path", "alpha", name).strip()).is_dir(), name
        output = run(binary, "autoremove")
        assert "daily cap reached" in output and "scan: 0 visited" in output, output
        print("PASS: real daemon removes one eligible fixture, retains dirty/unpushed/claimed/pinned work, then short circuits the cap")
    except BaseException:
        print((root / "daemon.log").read_text(), file=sys.stderr)
        raise
    finally:
        stop_daemon()
        log.close()
print("ALL OK")
