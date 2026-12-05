#!/usr/bin/env python3
"""Repeat two disposable Linux fixtures in a private, inspectable PID/workspace scope.
Usage: linux-cwd-repeats.py TEST_BINARY LABEL [exit-stress]
At most two fixture threads and two short-lived no-op child workers per invocation.
Every child is waited/reaped; output excludes process paths, arguments and environment.
A nonzero fixture exit makes this harness exit nonzero after retaining all JSON receipts.
"""
import concurrent.futures, json, os, re, subprocess, sys, threading, time
BINARY=sys.argv[1]
MODE=sys.argv[2]
A='autoremove::tests::a_scratch_merge_check_is_removable_only_while_its_unpushed_commits_are_all_merges'
B='worktree::tests::an_ignored_nested_repository_is_archived_with_its_history'
stop=threading.Event()
counts=[0,0]
any_failure=False
def churn(i):
    # Only our own short-lived no-op children; subprocess.run waits/reaps every one.
    while not stop.is_set():
        subprocess.run(['/bin/true'],check=True)
        counts[i]+=1
        time.sleep(0.001)
def run(label,filters,threads,rounds,with_churn=False):
    global any_failure
    pool=concurrent.futures.ThreadPoolExecutor(max_workers=2) if with_churn else None
    futures=[pool.submit(churn,i) for i in range(2)] if pool else []
    try:
        for iteration in range(rounds):
            command=[BINARY,*filters,'--exact',f'--test-threads={threads}','--nocapture']
            start=time.monotonic()
            try:
                p=subprocess.run(command,capture_output=True,text=True,timeout=45,env={**os.environ,'SETU_TEST_PROC_EVIDENCE':'1'})
            except (subprocess.TimeoutExpired,OSError) as error:
                # Do not print exception reprs containing a binary path or command argv.
                timeout=isinstance(error,subprocess.TimeoutExpired)
                print(json.dumps({'mode':MODE,'group':label,'iteration':iteration,'exit_code':124 if timeout else 127,'error':'fixture timeout' if timeout else 'cannot execute fixture binary'}),flush=True)
                raise SystemExit(124 if timeout else 127) from None
            any_failure |= p.returncode != 0
            summary=re.search(r'test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;',p.stdout)
            events=[]
            for line in p.stderr.splitlines():
                if line.startswith('SETU_PROC_CWD_EVIDENCE '): events.append(json.loads(line.split(' ',1)[1]))
            # Preserve public test names and diagnostics, never argv, cwd targets or /proc text.
            failures=[l.strip() for l in p.stdout.splitlines() if re.match(r'^test .* \.\.\. FAILED$',l)]
            refusal_pids=re.findall(r'cannot read cwd for live pid (\d+)',p.stdout+p.stderr)
            result={'mode':MODE,'harness_pid':os.getpid(),'group':label,'iteration':iteration,'test_threads':threads,'filters':filters,'exit_code':p.returncode,'elapsed_seconds':round(time.monotonic()-start,3),'passed':int(summary[2]) if summary else None,'failed':int(summary[3]) if summary else None,'ignored':int(summary[4]) if summary else None,'failed_tests':failures,'refusal_pids':refusal_pids,'reason_markers':[x for x in ['process table changed','cannot parse process identity','cannot read process identity','cannot recheck pid','refusing to remove','cannot read cwd','running tar','No such file or directory'] if x in p.stdout+p.stderr],'evidence':events,'noop_children_reaped':sum(counts)}
            print(json.dumps(result),flush=True)
            if summary is None or int(summary[2])+int(summary[3]) != len(filters):
                raise RuntimeError('test selection/execution did not match requested fixture count')
    finally:
        if pool:
            stop.set()
            for f in futures:f.result()
            pool.shutdown()
    stop.clear()
if sys.argv[3:] == ['exit-stress']:
    run('scratch-with-noop-exec',[A],1,40,True)
    run('pair-parallel-with-noop-exec-extra',[A,B],2,40,True)
else:
    run('isolated-scratch',[A],1,12)
    run('isolated-nested',[B],1,12)
    run('pair-serial',[A,B],1,12)
    run('pair-parallel',[A,B],2,24)
    run('pair-parallel-with-noop-exec',[A,B],2,24,True)

sys.exit(1 if any_failure else 0)
