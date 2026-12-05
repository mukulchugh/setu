#!/usr/bin/env python3
"""Two fresh ordinary clones, actual Linux servers, explicit trust and honest cleanup receipts.
Usage: python3 crates/setu/e2e/linux-cloud-e2e.py /absolute/path/to/setu
No GUI, DNS installation, login PATH, injected memory readings, or background service install.
"""
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

binary = str(Path(sys.argv[1]).resolve())
receipt = {"platform": sys.platform, "checks": [], "cleanup": "not attempted"}
reserved = {22, 8000, 8001, 8080, 8081, 8082, 8083, 8085, 9222, 31460, 50002}


def fingerprint(pid):
    try:
        f = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
        return None if f[0] in ("Z", "X") else f[19]
    except (OSError, IndexError):
        return None


with tempfile.TemporaryDirectory(prefix="setu-linux-") as tmp:
    root = Path(tmp)
    home = root / "setu"
    user = root / "user"
    user.mkdir()
    env = dict(os.environ, HOME=str(user), SETU_HOME=str(home), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    env.pop("SETU_TEST_PRESSURE", None)
    daemon = None
    owned = {}
    followers = []
    log = (root / "daemon.log").open("w")

    def check(name):
        receipt["checks"].append(name)
        print("PASS:", name, flush=True)

    def cmd(*args, cwd=None, ok=True):
        p = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=35)
        if ok:
            assert p.returncode == 0, (args[:3], p.stdout, p.stderr)
            return p.stdout
        return p

    def git(*args, cwd=None):
        return cmd("git", "-c", "user.name=Cloud Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0", *args, cwd=cwd)

    def api(command, **kwargs):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(30)
            client.connect(str(home / "state/d.sock"))
            client.sendall((json.dumps(dict(cmd=command, **kwargs)) + "\n").encode())
            with client.makefile() as stream:
                reply = json.loads(stream.readline())
        assert reply["ok"], reply
        return reply["data"]

    def until(predicate, seconds=12):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if predicate():
                return
            time.sleep(0.1)
        raise AssertionError("timed out waiting for workflow state")

    def free_port():
        while True:
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                port = s.getsockname()[1]
            if port not in reserved:
                return port

    def stop():
        if daemon is not None and daemon.poll() is None:
            daemon.terminate()
            daemon.wait(timeout=20)

    try:
        cmd(binary, "setup", "--dry-run")
        assert not (home / "config/config.toml").exists()
        cmd(binary, "setup")
        config = home / "config/config.toml"
        local = config.read_text().replace("proxy_port = 7777", f"proxy_port = {free_port()}")
        config.write_text(local)
        assert "path =" not in local
        assert not list(user.rglob("*.plist"))
        stopped = cmd(binary, "ls", ok=False)
        assert stopped.returncode != 0 and "setu daemon" in stopped.stderr
        check("clean-host setup writes local settings; missing daemon has explicit foreground fallback")

        for name in ("alpha", "beta"):
            seed = root / f"{name}-seed"
            seed.mkdir()
            git("init", "-q", "-b", "main", cwd=seed)
            (seed / ".gitignore").write_text(".cache/\n.configured\n")
            (seed / "index.html").write_text(name + "\n")
            (seed / "serve.py").write_text("import http.server,os,sys\nprint(os.getenv('SERVICE_TOKEN','no-token'),flush=True)\nhttp.server.HTTPServer(('127.0.0.1',int(sys.argv[1])),http.server.SimpleHTTPRequestHandler).serve_forever()\n")
            (seed / "setu.project.toml").write_text(f'''schema_version = 1
name = "{name}"
[environment]
required = ["SERVICE_TOKEN"]
[ports.web]
[procs.web]
run = "exec python3 -u serve.py {{port.web}}"
port = "web"
[[setup.step]]
name = "configure"
run = "printf {name} > .configured"
[[disk.item]]
name = "cache"
kind = "output"
paths = [".cache"]
clean_after = "0s"
''')
            git("add", ".", cwd=seed)
            git("commit", "-qm", "portable project", cwd=seed)
            origin = root / f"{name}-origin.git"
            git("clone", "-q", "--bare", str(seed), str(origin))
            checkout = root / name
            git("clone", "-q", str(origin), str(checkout))
            assert not (checkout / ".configured").exists()
            overrides = root / f"{name}-local.toml"
            overrides.write_text('max_running = 1\n[worktree]\nmin_free = "1MiB"\n')
            preview = cmd(binary, "project", "inspect", str(checkout), "--overrides", str(overrides))
            assert "max_running = 1" in preview and not (checkout / ".configured").exists()
            refusal = cmd(binary, "project", "import", str(checkout), ok=False)
            assert refusal.returncode != 0 and "--trust" in refusal.stderr
            assert not (home / f"config/projects/{name}.toml").exists()
            cmd(binary, "project", "import", str(checkout), "--trust", "--overrides", str(overrides))
            assert config.read_text() == local
            assert not (checkout / ".configured").exists()
        check("two unrelated normal clones import schema-1 snapshots only after trust; local limits override; host policy stays local")
        source = root / "alpha/setu.project.toml"
        source.write_text(source.read_text() + '\n[[setup.step]]\nname = "unreviewed"\nrun = "touch .unreviewed"\n')
        imported = home / "config/projects/alpha.toml"
        snapshot = imported.read_text()
        cmd(binary, "project", "inspect", str(root / "alpha"))
        refusal = cmd(binary, "project", "import", str(root / "alpha"), "--trust", ok=False)
        assert refusal.returncode != 0 and "--replace" in refusal.stderr
        assert imported.read_text() == snapshot

        daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=log, stderr=log)
        until(lambda: (home / "state/d.sock").exists())
        for name in ("alpha", "beta"):
            cmd(binary, "env", "set", "project", name, "SERVICE_TOKEN=synthetic-cloud-canary", "--secret")
            cmd(binary, "new", name, "feature/one", "--start")
        until(lambda: len([r for r in api("ls") if r["status"] == "running"]) == 2)
        rows = api("ls")
        assert len({r["ports"]["web"] for r in rows}) == 2
        for r in rows:
            path = Path(r["worktree"])
            assert (path / ".configured").read_text() == r["run"].split("/")[0]
            assert not (path / ".unreviewed").exists(), "repo edits do not activate new snapshot commands"
            for proc in r["procs"]:
                owned[proc["pid"]] = fingerprint(proc["pid"])
                assert owned[proc["pid"]]
            direct = cmd(binary, "url", r["run"], "--direct").strip()
            address = urlsplit(direct)
            conn = http.client.HTTPConnection(address.hostname, address.port, timeout=3)
            conn.request("GET", "/")
            assert conn.getresponse().read().decode().strip() == r["run"].split("/")[0]
            conn.close()
            routed = urlsplit(r["url"])
            proxy_port = json.loads((home / "state/proxy.json").read_text())["port"]
            conn = http.client.HTTPConnection("127.0.0.1", proxy_port, timeout=3)
            conn.request("GET", "/", headers={"Host": routed.netloc})
            assert conn.getresponse().read().decode().strip() == r["run"].split("/")[0]
            conn.close()
            logs = cmd(binary, "logs", r["run"])
            raw = (home / "logs" / r["run"] / "web.log").read_text()
            assert "synthetic-cloud-canary" in raw, "fixture token must actually reach the managed job"
            assert "synthetic-cloud-canary" not in logs and "redacted:" in logs, logs.replace("synthetic-cloud-canary", "[unredacted-test-canary]")
            (path / ".cache").mkdir()
            (path / ".cache/generated").write_text("disposable")
        check("actual Linux managed servers: distinct leased ports, proxy Host routing and direct URLs, setup commands, redacted local secrets")
        follow_output = root / "follow.log"
        with follow_output.open("w") as f:
            follower = subprocess.Popen([binary, "logs", "alpha/feature-one", "-f"], env=env, stdout=f, stderr=subprocess.PIPE)
            followers.append(follower)
            until(lambda: "redacted:" in follow_output.read_text())
            follower.terminate()
            follower.wait(timeout=5)
        assert "synthetic-cloud-canary" not in follow_output.read_text()
        for database in (home / "state").glob("setu.db*"):
            assert b"synthetic-cloud-canary" not in database.read_bytes(), "secret values must not enter state"
        check("CLI follow also uses redaction; state database contains no synthetic secret value")

        cmd(binary, "claim", "alpha/feature-one", "--as", "cloud-test")
        assert api("ls")[0]["claim"]["holder"] == "cloud-test"
        refusal = cmd(binary, "rm", "alpha/feature-one", "--force", ok=False)
        assert refusal.returncode != 0 and "claim" in refusal.stderr
        cmd(binary, "release", "alpha/feature-one", "--as", "cloud-test")
        cmd(binary, "down", "alpha/feature-one")
        cmd(binary, "down", "beta/feature-one")
        until(lambda: all(fingerprint(p) != start for p, start in owned.items()))
        check("claim/release and incarnation-checked shutdown work; --force cannot bypass a live claim")

        mem = json.loads(cmd(binary, "heavy", "--json"))["memory"]
        assert mem["ram"] and 0 <= mem["free_percent"] <= 100, mem
        cap = Path("/sys/fs/cgroup/memory.max").read_text().strip()
        if cap != "max":
            assert mem["ram"] <= int(cap), mem
        assert "visible cgroup" in mem["basis"]
        assert cmd(binary, "heavy", "--", "sh", "-c", "exit 7", ok=False).returncode == 7
        receipt["memory"] = mem
        check("heavy admission reads actual visible container headroom; child exit status is preserved")

        report = api("disk.report")
        candidates = [i for wt in report["worktrees"] for i in wt["items"]]
        assert len(candidates) == 2, candidates
        unknown = [i for i in candidates if "could not verify active use" in i["reason"]]
        diagnostic = cmd(binary, "doctor", "--json", ok=False)
        checks = json.loads(diagnostic.stdout)
        coverage = next(c for c in checks if c["name"] == "cleanup process coverage")
        assert coverage["ok"] == (not bool(unknown)), checks
        assert not any(c["name"] in ("login PATH", "launch agent") for c in checks)
        assert next(c for c in checks if c["name"] == "foreground daemon")["ok"]
        receipt["doctor"] = {"exit_code": diagnostic.returncode, "cleanup_coverage": coverage}
        preview = cmd(binary, "disk", "clean")
        applied = api("disk.clean", apply=True)
        if unknown:
            assert "could not verify active use" in preview
            assert not applied["items"] and len(applied["blocked"]) == 2
            for r in rows:
                assert (Path(r["worktree"]) / ".cache/generated").exists()
                refusal = cmd(binary, "rm", r["run"], "--force", ok=False)
                assert refusal.returncode != 0 and "processes" in refusal.stderr
            receipt["cleanup"] = {"status": "BLOCKED", "reason": unknown[0]["reason"], "fallback": "dedicated inspectable PID namespace or qualified host; no bypass"}
            check("unknown process coverage is explicit in preview/apply and hard-blocks forced worktree deletion")
        else:
            assert all(i["eligible"] for i in candidates), candidates
            assert len(applied["items"]) == 2 and all("error" not in i for i in applied["items"]), applied
            assert all(not (Path(r["worktree"]) / ".cache").exists() for r in rows)
            receipt["cleanup"] = {"status": "VERIFIED", "scope": "current PID namespace"}
            check("fully inspectable PID namespace: preview and rechecked cleanup remove only declared ignored outputs")
        plan = cmd(binary, "autoremove", "--plan")
        assert "synthetic-cloud-canary" not in plan
        check("cleanup plan remains read-only and works with automatic removal disabled")

        # Foreground task termination also stops the servers this daemon started.
        cmd(binary, "up", next(r["worktree"] for r in rows if r["run"].startswith("beta/")))
        until(lambda: any(r["status"] == "running" for r in api("ls")))
        for r in api("ls"):
            for proc in r["procs"]:
                owned[proc["pid"]] = fingerprint(proc["pid"])
        stop()
        assert all(fingerprint(p) != start for p, start in owned.items())
        check("foreground SIGTERM ends daemon-owned servers; no long-lived login service or Desktop is required")
    except BaseException:
        print((root / "daemon.log").read_text().replace("synthetic-cloud-canary", "[test-canary]"), file=sys.stderr)
        raise
    finally:
        stop()
        for follower in followers:
            if follower.poll() is None:
                follower.terminate()
            follower.wait(timeout=5)
        for pid, start in owned.items():
            if start is not None and fingerprint(pid) == start:
                os.killpg(pid, signal.SIGKILL)  # only groups this test started, with incarnation proof
        log.close()
    print(json.dumps(receipt, indent=2))
print("CORE WORKFLOW OK; cleanup availability is reported separately")
