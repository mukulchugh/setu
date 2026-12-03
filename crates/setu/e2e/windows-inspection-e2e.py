#!/usr/bin/env python3
"""Read-only CLI contracts in disposable repos. Host runs are NOT native Windows proof.
Usage: python3 windows-inspection-e2e.py /absolute/path/to/setu[.exe]
"""
import hashlib,json,os,shlex,subprocess,sys,tempfile,tomllib,time,signal
from pathlib import Path
binary=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='setu-inspect-contract-') as tmp:
    root=Path(tmp);state=root/'state';user=root/'user'
    (state/'config/projects').mkdir(parents=True);user.mkdir()
    (state/'config/config.toml').write_text('# HOST-POLICY-CANARY\n[auto_remove]\nenabled=true\ndaily_cap=1\n')
    env=dict(os.environ,HOME=str(user),USERPROFILE=str(user),SETU_HOME=str(state),LOCALAPPDATA=str(user/'AppData/Local'),GIT_CONFIG_NOSYSTEM='1',GIT_CONFIG_GLOBAL=os.devnull,GIT_TERMINAL_PROMPT='0')
    def cmd(*args,ok=0,cwd=None):
        p=subprocess.run(args,env=env,cwd=cwd,capture_output=True,text=True,timeout=35)
        assert p.returncode==ok, (args[:2],p.returncode,p.stdout,p.stderr)
        return p
    def git(*args,cwd=None):return cmd('git','-c','user.name=Fixture','-c','user.email=fixture@example.invalid','-c','commit.gpgsign=false','-c','maintenance.auto=false','-c','gc.auto=0',*args,cwd=cwd)
    def fingerprint():
        return {str(p.relative_to(root)):hashlib.sha256(p.read_bytes()).hexdigest() for p in root.rglob('*') if p.is_file() and not p.is_symlink()}
    repos=[]
    for i,name in enumerate(['alpha spaced','beta-\u03bc']):
        repo=root/name;repo.mkdir();git('init','-q','-b','main',cwd=repo)
        marker=root/f'COMMAND-MUST-NOT-RUN-{i}'
        argv=[sys.executable,'-c',f"open({str(marker)!r},'w').write('unexpected')"]
        command=subprocess.list2cmdline(argv) if sys.platform=='win32' else shlex.join(argv)
        text=f'''schema_version=1
name="project{i}"
[ports.web]
[procs.web]
run={json.dumps(command)}
port="web"
[[setup.step]]
name="never-run"
run={json.dumps(command)}
'''
        (repo/'README.md').write_text(name);(repo/'setu.project.toml').write_text(text)
        (repo/'.setu.json').write_text(json.dumps({'install':command,'managedBy':'fixture'}))
        git('add','.',cwd=repo);git('commit','-qm','fixture',cwd=repo)
        linked=root/f'linked {i}';git('worktree','add','-qb','feat/kept',str(linked),cwd=repo)
        (linked/'dirty.txt').write_text('must survive')
        git('worktree','lock',str(linked),'--reason','fixture-active',cwd=repo)
        override=root/f'override-{i}.toml';override.write_text('max_running=1\n[worktree]\nmin_free="1MiB"\n')
        repos.append((repo,linked,override,marker,text))
    before=fingerprint()
    # Git redirection from a caller shell must not rebind explicit repository queries.
    env.update(GIT_DIR=str(repos[1][0]/".git"),GIT_WORK_TREE=str(repos[1][0]),GIT_COMMON_DIR=str(repos[1][0]/".git"))
    assert '(inspection-only)' in cmd(binary,'--version').stdout
    assert 'read-only' in cmd(binary,'--help').stdout
    doctor=json.loads(cmd(binary,'doctor','--json',ok=1).stdout)
    assert doctor['mode']=='inspection-only' and doctor['cleanup']['status']=='blocked'
    assert doctor['cleanup']['ownership']=='unknown' and doctor['cleanup']['live_use']=='unknown'
    assert not doctor['cleanup']['force_bypass']
    for repo,linked,override,marker,text in repos:
        report=json.loads(cmd(binary,'worktrees',str(repo),'--json').stdout)
        assert not report['cleanup_authorized'] and report['source']=='git inventory'
        row=next(e for e in report['entries'] if Path(e['path']).resolve()==linked.resolve())
        assert row['branch']=='feat/kept' and row['locked']=='fixture-active'
        preview=cmd(binary,'project','inspect',str(repo),'--overrides',str(override)).stdout
        assert 'max_running = 1' in preview and 'no project commands executed' in preview.lower()
        assert Path(tomllib.loads(preview)['repo']).resolve()==(repo/'.git').resolve()
        assert 'import is unavailable' in preview.lower()
        cmd(binary,'project','import',str(repo),'--trust',ok=1)
        for args in [('rm',str(linked),'--force'),('autoremove','--apply','fixture'),('disk','clean','--apply','--include-unmanaged'),('heavy','--',sys.executable,'-c','raise Exception()'),('daemon',),('setup',),('env','reveal','FIXTURE')]:
            p=cmd(binary,*args,ok=1);assert 'unavailable' in p.stderr
        assert not marker.exists() and (linked/'dirty.txt').read_text()=='must survive'
        (repo/'setu.project.toml').write_text("schema_version=1\nname='p'\n[env]\nTOKEN='PRIVATE-CANARY-NOT-TO-ECHO'\n")
        p=cmd(binary,'project','inspect',str(repo),ok=1)
        assert 'PRIVATE-CANARY' not in p.stdout+p.stderr
        (repo/'setu.project.toml').write_text(text)
    assert cmd(binary,'recipes','--shipped').stdout
    cmd(binary,'worktrees',str(root/'not-a-repository'),'--json',ok=1)
    assert fingerprint()==before,'inspection CLI changed fixture files or host policy'
    timeout_proof='NOT RUN: Linux-only owned-child fixture; native Windows remains unqualified'
    if sys.platform=='linux':
        fakebin=root/'fakebin';fakebin.mkdir();pidfile=root/'owned-query.json';fake=fakebin/'git'
        fake.write_text('#!'+sys.executable+'\nimport os,json,time\nfrom pathlib import Path\ns=Path("/proc/self/stat").read_text().rsplit(") ",1)[1].split()\nPath('+repr(str(pidfile))+').write_text(json.dumps({"pid":os.getpid(),"ticks":s[19]}))\ntime.sleep(60)\n')
        fake.chmod(0o700);env['PATH']=str(fakebin)+os.pathsep+os.environ['PATH']
        began=time.monotonic();p=cmd(binary,'worktrees',str(repos[0][0]),'--json',ok=1)
        elapsed=time.monotonic()-began
        assert 'timed out' in p.stderr and elapsed<13,(elapsed,p.stderr)
        identity=json.loads(pidfile.read_text());proc=Path('/proc')/str(identity['pid'])/'stat'
        try:
            current=proc.read_text().rsplit(') ',1)[1].split()
            live=current[19]==identity['ticks'] and current[0] not in ['Z','X']
        except FileNotFoundError:live=False
        if live:
            # Only our recorded same-incarnation fixture, never a PID pattern or unknown process.
            os.kill(identity['pid'],signal.SIGKILL)
        assert not live,'timed-out owned query remained live'
        timeout_proof={'platform':'linux','elapsed_seconds':round(elapsed,3),'recorded_same_incarnation_not_live':True,'native_windows_proof':False}
    receipt={'owned_query_timeout':timeout_proof,'executed_on':sys.platform,'windows_python_runtime':sys.platform=='win32','native_windows_qualification':'not inferred from sys.platform; requires verified runner provenance','mode':'inspection-only','repositories':2,'worktree_inventory':'real Git; locked/dirty fixtures retained','manifest':'shared schema and local overrides; setup/sidecars not executed','blocked_routes':'mutation, runtime, secrets, heavy and cleanup all nonzero','doctor_exit_code':1,'filesystem_fingerprint_unchanged':True,'full_runtime_qualification':False}
    print(json.dumps(receipt,indent=2));print('READ-ONLY CLI CONTRACTS PASS; native platform qualification is separate')
