import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [bin, local] = process.argv.slice(2).map(x => path.resolve(x));
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'devq-profile-'));
const host = path.join(root, 'host.json');
const env = {PATH: process.env.PATH, HOME:root, TMPDIR:root, DEVQ_FIXTURE_HOST:host,
  DEVQ_FIXTURE_LOCK:path.join(root, 'fixture.lock')};
const opts = {env, cwd:root, timeout:5000};
const run = (args, code=0, exe=bin) => {
  const out=spawnSync(exe,args,{...opts,encoding:'utf8'});
  assert.equal(out.status,code,JSON.stringify([args,out.stderr,out.stdout,out.error]));
  return out.stdout.trim();
};
const status = () => JSON.parse(run(['status','--brief','--json']));
const command = ['--','/usr/bin/true'];
const lock = key => ['--lock',key];
const start = args => {
  const proc = spawn(bin,args,{...opts,stdio:['pipe','pipe','inherit']});
  const done = once(proc,'exit');
  return {proc,done};
};
async function until(test) {
  for(let i=0;i<100;i++) {
    if(test())return;
    await delay(20);
  }
  assert.fail(JSON.stringify(status()));
}
const holder = ['--','/bin/cat'];
const policy = ['profile','init','--pool','browser=2'];
try {
  for (const exe of [bin,local].filter(Boolean)) {
    const probe=spawnSync(exe,['--version'],{...opts,encoding:'utf8',env:{...env,DEVQ_FIXTURE_LOCK:undefined}});
    assert.equal(probe.status,64,'refuse to initialize a non-fixture binary');
    assert.match(probe.stderr,/isolated/);
  }
  run([...lock('before-init'),...command],64);
  run(policy);
  assert.equal(status().active.length,0);
  const why = JSON.parse(run(['why','--json',...lock('device:a'),'--share','device:a',...command]));
  assert.equal(why.budget,null);
  assert.equal(why.locks['device:a'],'exclusive');
  assert.equal(status().revision,0);
  // The owner lacks execute permission despite the world execute bit.
  if (process.getuid() !== 0) {
    const denied = path.join(root,'true');
    fs.writeFileSync(denied,'#!/bin/sh\nexit 37\n',{mode:0o601});
    fs.chmodSync(denied,0o601);
    const found = spawnSync(bin,[...lock('path-check'),'--','true'],{...opts,env:{...env,PATH:root+':/usr/bin'}});
    assert.equal(found.status,0,found.stderr.toString());
  }
  for (const [PATH,expected] of [[undefined,0],['',127]]) {
    const found = spawnSync(bin,[...lock('path-check'),'--','echo','ok'],{...opts,env:{...env,PATH}});
    assert.equal(found.status,expected,found.stderr.toString());
  }
  const copy = path.join(root,'other-build');
  fs.copyFileSync(bin,copy);
  run(['why',...command],64,copy);
  run(['--hook'],64,copy);
  run(['--lock','tcp:65536',...command],64);
  const port = JSON.parse(run(['why','--lock','tcp:080','--share','tcp:80',...command]));
  assert.equal(port.locks['tcp:80'],'exclusive');
  fs.mkdirSync(path.join(root,'out'));
  fs.symlinkSync('out',path.join(root,'alias'));
  const dir = x => JSON.parse(run(['why','--directory',x,...command])).locks;
  assert.deepEqual(dir('out'),dir('alias'));
  // Deliberately absent fixture sensor files must never be read by these paths.
  const a=start([...lock('device:a'),...holder]);
  await until(()=>status().active.length===1);
  run(['profile','resolve',String(status().active[0].id),'--confirmed-stopped'],64);
  run(['profile','switch','--pool','browser=3'],64);
  const b=start([...lock('out'),...lock('device:a'),'--quota','browser=2',...holder]);
  await until(()=>status().waiting.length===1);
  run([...lock('out'),'--quota','browser=2',...command]);
  // A waiter needing both locks permits bounded use of its free lock.
  for(let i=0;i<2;i++)run([...lock('out'),'--max-wait','500ms',...command]);
  run([...lock('out'),'--max-wait','60ms',...command],124);
  run([...lock('unrelated'),...command]);
  run([...lock('device:a'),'--max-wait','40ms',...command],124);
  run(['--quota','browser=3',...command],64);
  fs.writeFileSync(host,JSON.stringify({cores:8,ram_mib:8192,cpu_pct:5,memory:'normal',thermal:'nominal',available_mib:4096,swapouts:0}));
  run(['--exclusive','--max-wait','40ms',...command],124);
  a.proc.stdin.end();
  assert.equal((await a.done)[0],0);
  await until(()=>status().active.length===1 && !status().waiting.length);
  run(['--quota','browser=1','--max-wait','50ms',...command],124);
  b.proc.stdin.end();
  assert.equal((await b.done)[0],0);
  // --exclusive takes the machine lock, not the whole CPU/memory pool.
  const machine = start(['--exclusive','--budget','1:1:128',...holder]);
  await until(()=>status().active[0]?.child);
  run(['--budget','1:1:512','--max-wait','700ms',...command]);
  run(['--budget','1:1:512','--share','machine','--max-wait','60ms',...command],124);
  machine.proc.stdin.end();
  assert.equal((await machine.done)[0],0);
  const reader = start(['--share','device:a',...holder]);
  await until(()=>status().active.length===1);
  run(['--share','device:a',...command]);
  const writer=start([...lock('device:a'),...holder]);
  await until(()=>status().waiting.length===1);
  run(['--share','device:a','--max-wait','40ms',...command],124);
  writer.proc.kill('SIGTERM');
  assert.equal((await writer.done)[0],143);
  reader.proc.stdin.end();
  await reader.done;
  assert.deepEqual(status().waiting,[]);
  run([...lock('x'),'--','/no/such/tool'],127);
  assert.deepEqual(status().active,[]);
  fs.writeFileSync(host,JSON.stringify({cores:8,ram_mib:8192,cpu_pct:5,memory:'normal',thermal:'nominal',available_mib:4096,swapouts:0}));
  assert.equal(run(['--budget','2:3:512','--','/usr/bin/printenv','DEVQ_WORKERS']),'3');
  assert.equal(run([...lock('argv0'),'--','sh','-c','printf "%s" "$0"']),'sh');
  // Waiting for a quota must never reserve CPU on behalf of the waiter.
  const full = start(['--quota','browser=2',...holder]);
  await until(()=>status().active[0]?.child);
  const quotaWaiter = start(['--quota','browser=1','--budget','1:1:128',...command]);
  await until(()=>status().waiting[0]?.reason==='quota');
  for(let i=0;i<5;i++)run(['--budget','1:1:128','--max-wait','500ms',...command]);
  full.proc.stdin.end();
  assert.equal((await full.done)[0],0);
  assert.equal((await quotaWaiter.done)[0],0);
  run(['status','--watch','--once'],64);
  run(['status','--brief','--json','--json'],64);
  assert.match(run([]), /0 active/);
  const showing=start([...lock('secret-key'),'--budget','2:3:512',...holder]);
  await until(()=>status().active[0]?.child);
  const queued=start([...lock('secret-key'),'--','sh','-c','echo secret-value']);
  try {
    await until(()=>status().waiting.length===1);
    const before=status();
    const report=run(['status','--once']);
    assert.match(report,/1 active.*1 waiting/s);
    assert.match(report,/cat/);
    assert.match(report,/Oldest\s+sh -c/);
    assert.doesNotMatch(report,/secret|\x1b/);
    const details=JSON.parse(run(['--status','--once','--json']));
    assert.equal(details.pool.jobs[0].workers,3);
    assert.equal(details.pool.reserved_cores,3);
    assert.equal(details.reserved_mib,512);
    assert.equal(details.room_mib,2560);
    assert.equal(details.waiting.jobs[0].reason,'lock');
    assert.ok(details.waiting.jobs[0].wait_ms>0);
    assert.doesNotMatch(JSON.stringify(details),/secret/);
    assert.deepEqual(status(),before);
  } finally {
    showing.proc.stdin.end();
    await Promise.all([showing.done,queued.done]);
  }
  const cache = () => JSON.parse(fs.readFileSync(path.join(root,'devq-profile','state.json'))).ticks;
  assert.ok(cache()?.[0]>0);
  // A cold sample has two endpoints. A fast successor must still have a
  // mature baseline even if the most recent endpoint is only a few ms old.
  const history = () => JSON.parse(fs.readFileSync(path.join(root,'devq-profile','state.json'))).baseline;
  assert.ok(history()?.[0]>0 && history()[0]<=cache()[0], 'missing earlier raw ticks');
  const saved = cache();
  run([...lock('directory'),...command]);
  assert.deepEqual(cache(),saved);
  fs.writeFileSync(host,JSON.stringify({...JSON.parse(fs.readFileSync(host)),available_mib:1650}));
  assert.equal(run(['--budget','1:3:512','--','/usr/bin/printenv','DEVQ_WORKERS']),'1');
  fs.writeFileSync(host,JSON.stringify({...JSON.parse(fs.readFileSync(host)),available_mib:4096}));
  run(['--budget','2:3:9000',...command],64);
  const normal=JSON.parse(fs.readFileSync(host));
  fs.writeFileSync(host,JSON.stringify({...normal,available_mib:8000}));
  run(['--max-wait','250ms','--budget','2:2:5000',...command]);
  fs.writeFileSync(host,JSON.stringify(normal));
  const memory=start(['--budget','1:1:2048',...holder]);
  await until(()=>status().active[0]?.child);
  run(['--budget','1:1:2048','--max-wait','60ms',...command],124);
  // Limited backfill applies when headroom would fit without active reservations.
  const large=start(['--budget','1:1:2048',...command]);
  await until(()=>status().waiting.length===1);
  for(let i=0;i<3;i++)run(['--budget','1:1:128','--max-wait','500ms',...command]);
  run(['--budget','1:1:128','--max-wait','100ms',...command],124);
  memory.proc.stdin.end();
  await memory.done;
  assert.equal((await large.done)[0],0);
  fs.writeFileSync(host,JSON.stringify({...normal,memory:null}));
  assert.equal(run(['--budget','1:3:512','--','/usr/bin/printenv','DEVQ_WORKERS']),'1');
  run(['--budget','2:3:512',...command],64);
  // A sandbox may expose VM and swap counters but no pressure level.
  // Automatic jobs can still use their proportional share, never a blind grant.
  assert.equal(run(['--','/usr/bin/printenv','DEVQ_WORKERS']),'2');
  fs.writeFileSync(host,JSON.stringify({...normal,memory:null,available_mib:1950}));
  assert.equal(run(['--','/usr/bin/printenv','DEVQ_WORKERS']),'1');
  fs.writeFileSync(host,JSON.stringify({...normal,memory:null,available_mib:null}));
  run(['--budget','1:1:512',...command],64);
  fs.writeFileSync(host,JSON.stringify(normal));
  // The shared gate is the wake channel. An unrelated task can finish
  // without disturbing a sleeper, but releasing its blocker must notify it.
  const notice = () => fs.statSync(path.join(root,'devq-profile','gate'),{bigint:true}).mtimeNs;
  for (const flags of [
    [...lock('busy'),'--single'],
    ['--quota','browser=2'],
    ['--budget','4:4:128'],
  ]) {
    const held = start([...flags,...holder]);
    await until(()=>status().active[0]?.child);
    const queued = start([...flags,'--max-wait','2s',...command]);
    await until(()=>status().waiting.length===1);
    const before = notice();
    run([...lock('independent'),...command]);
    const unrelated = notice();
    assert.equal(status().waiting.length,1);
    held.proc.stdin.end();
    assert.equal((await held.done)[0],0);
    assert.equal((await queued.done)[0],0);
    assert.equal(unrelated,before,'unrelated command woke '+flags);
    assert.notEqual(notice(),unrelated,'release did not notify '+flags);
  }
  // Real memory headroom can recover when an unbudgeted command exits.
  // A deadline shorter than the pressure timer still needs that signal.
  const reserve = start(['--budget','1:1:2048',...holder]);
  const external = start([...lock('independent'),...holder]);
  await until(()=>status().active.filter(x=>x.child).length===2);
  const low = start(['--budget','1:1:2048','--max-wait','900ms',...command]);
  await until(()=>status().waiting.length===1);
  assert.equal(status().waiting[0].reason,'reserved');
  fs.writeFileSync(host,JSON.stringify({...normal,available_mib:6500}));
  external.proc.stdin.end();
  assert.equal((await external.done)[0],0);
  const result = await low.done;
  reserve.proc.stdin.end();
  await reserve.done;
  assert.equal(result[0],0,'memory recovery missed before deadline');
  fs.writeFileSync(host,JSON.stringify(normal));
  run(['--budget','1:3:400','--budget','4:4:400',...command],64);
  run(['--lock','nested','--',bin,'--lock','nested',...command],64);
  run(['--budget','1:1:128','--','/bin/sh','-c','exit 17'],17);
  const busy = JSON.parse(fs.readFileSync(host));
  fs.writeFileSync(host,JSON.stringify({...busy,cpu_pct:99}));
  const block=start(['--budget','1:2:128',...lock('other'),...command]);
  await until(()=>status().waiting.length===1);
  run([...lock('other'),...command]);
  block.proc.kill('SIGTERM');
  assert.equal((await block.done)[0],143);
  // Automatic budgets reserve cold memory and share the remaining RAM.
  fs.writeFileSync(host,JSON.stringify({...busy,cores:15,ram_mib:65536,available_mib:10000}));
  run(['--max-wait','75ms',...command],124);
  run(['--single','--max-wait','75ms',...command],124);
  run(['--budget','1:1:128',...command]);
  fs.writeFileSync(host,JSON.stringify({...busy,cores:15,ram_mib:65536,available_mib:24000}));
  assert.equal(run(['--','/usr/bin/printenv','DEVQ_WORKERS']),'2');
  const first = start(['--single', ...holder]);
  await until(()=>status().active[0]?.child);
  // Leave room for the first unknown process to grow. Declared small work
  // can still use the gap, and an observed quiet process can share it.
  const free = available_mib => fs.writeFileSync(host,JSON.stringify(
    {...busy,cores:15,ram_mib:65536,available_mib}));
  free(20480);
  run(['--single','--max-wait','100ms',...command],124);
  run(['--budget','1:1:256','--max-wait','300ms',...command]);
  free(24576);
  assert.equal(run(['--','/usr/bin/printenv','DEVQ_WORKERS']),'2');
  fs.writeFileSync(host,JSON.stringify({...busy,cores:15,ram_mib:65536,available_mib:15000}));
  run(['--single','--max-wait','75ms',...command],124);
  free(20480);
  run(['--single','--max-wait','3s',...command]);
  assert.equal(status().active.length,1);
  first.proc.stdin.end();
  await first.done;
  // The scheduled queue review consumes the same completed-job log. A
  // process without a tree sample must not be reported as using zero MiB.
  const timings=path.join(root,'.local/state/dev-limit/timings.jsonl');
  const rows=fs.readFileSync(timings,'utf8').trim().split('\n').map(JSON.parse);
  assert(rows.some(r=>r.request_mib===4096 && r.tree_samples>=2 && r.peak_mib>0));
  assert(rows.some(r=>r.tree_samples===0 && r.cpu_seconds_exit>=0 && (r.peak_mib==null || r.peak_mib>0)));
  assert(rows.some(r=>r.queue_timeout===true && r.run_ms===null));
  assert(rows.some(r=>r.queue_signal===15 && r.run_ms===null));
  const review=JSON.parse(run(['--queue-review']));
  assert(review.last_24h);
  assert.equal(JSON.parse(run(['--queue-review'])).already_checked,true);
  fs.writeFileSync(host,JSON.stringify(busy));
  // Verify actual admission and child settings, not just classification.
  fs.writeFileSync(host,JSON.stringify({...busy,cores:12,ram_mib:32768,available_mib:32000}));
  fs.writeFileSync(path.join(root,'scenario.sh'),'if false; then\n  stress-ng --timeout 1s\nfi\nexec /bin/cat\n');
  const pressure=['--','/bin/sh','scenario.sh'];
  for(const [first,second] of [[pressure,command],[holder,pressure]]) {
    const held=start(['--single',...first]);
    try {
      await until(()=>status().active[0]?.child);
      run(['--single','--max-wait=90ms',...second],124);
    } finally {
      held.proc.stdin.end();
      await held.done;
    }
  }
  const config=path.join(root,'.config/devq/config.json');
  fs.mkdirSync(path.dirname(config),{recursive:true});
  // Pool capacity already accounts for busy_at. Residual CPU noise on
  // an idle machine must not permanently exclude a full fixed request.
  fs.writeFileSync(host,JSON.stringify({...busy,cores:4,cpu_pct:1}));
  fs.writeFileSync(config,'{"adaptive":{"busy_at":90}}');
  run(['--budget','4:4:128','--max-wait','300ms',...command],64);
  fs.writeFileSync(config,'{"adaptive":{"busy_at":100}}');
  assert.equal(run(['--budget','4:4:128','--max-wait','500ms','--','/usr/bin/printenv','DEVQ_WORKERS']),'4');
  fs.writeFileSync(host,JSON.stringify({...busy,cores:12,ram_mib:32768,available_mib:32000}));
  fs.writeFileSync(config,'{"workers":4}');
  // A guaranteed two-worker grant must survive nested dispatch on an idle host.
  assert.equal(run(['--budget','2:2:4096','--',bin,'--','/usr/bin/printenv','DEV_LIMIT_WORKERS']),'2');
  fs.writeFileSync(config,'{"workers":1}');
  assert.equal(run(['--','/usr/bin/printenv','DEV_LIMIT_WORKERS']),'1');
  assert.equal(run(['--',bin,'--','/usr/bin/printenv','DEV_LIMIT_WORKERS']),'1');
  assert.equal(JSON.parse(run(['--explain','--','adb','logcat'])).lane,'direct');
  assert.equal(JSON.parse(run(['--explain','--single','--','adb','logcat'])).lane,'pool');
  fs.writeFileSync(config,'{"workers":0}');
  run(command,64);
  fs.unlinkSync(config);
  fs.writeFileSync(path.join(root,'package.json'),'{"scripts":{"test":"jest"}}');
  const pnpm=path.join(root,'pnpm');
  fs.writeFileSync(pnpm,'#!/bin/sh\nprintenv NODE_OPTIONS\nprintenv JEST_MAX_WORKERS\n',{mode:0o700});
  const preload=run(['--single','--',pnpm,'run','test','--maxWorkers=9']);
  assert.match(preload,/dev_limit_jest\.cjs.*\n1$/);
  // Run after the cold-start cases because this records a cat sample.
  // JSON and CLI requests compete for the same resources. An interrupted
  // waiter must never inherit the owner's locks or quota.
  const plugins = path.join(root,'.config/devq/plugins.d');
  fs.mkdirSync(plugins,{recursive:true});
  const suite = path.join(plugins,'suite.json');
  const quota = (purpose,count=1) => ({pool:'browser',purpose,count});
  const register = rules => fs.writeFileSync(suite,JSON.stringify({version:4,name:'suite',rules:rules.map(({command,...require})=>({when:{command},require}))}));
  register([{command:'cat',quotas:[quota('test'),quota('test'),quota('setup')],
    locks:[{key:'tcp:080',access:'exclusive'}],budget:{min:1,max:2,mib:512}}]);
  const planned = JSON.parse(run(['why','--json','--rules',...holder])).plan;
  assert.deepEqual(planned.quotas,{browser:2});
  assert.equal(planned.locks['tcp:80'],'exclusive');
  const pluginOwner = start(holder);
  await until(()=>status().active[0]?.child);
  run([...lock('tcp:80'),'--max-wait','60ms',...command],124);
  run(['--quota','browser=1','--max-wait','60ms',...command],124);
  run([...lock('unrelated'),...command]);
  const pluginWaiter = start(holder);
  await until(()=>status().waiting.length===1);
  pluginWaiter.proc.kill('SIGTERM');
  assert.equal((await pluginWaiter.done)[0],143);
  assert.equal(status().waiting.length,0);
  run(['--share','tcp:80','--max-wait','60ms',...command],124);
  pluginOwner.proc.stdin.end();
  assert.equal((await pluginOwner.done)[0],0);
  run(['--quota','browser=2',...lock('tcp:80'),...command]);
  register([{command:'cat',quotas:[quota('build',3)]}]);
  run(['why','--json',...holder],64);
  register([{command:'cat',quotas:[{pool:'missing',purpose:'a',count:1}]}]);
  run(['why','--json',...holder],64);
  // Automatic admission cannot grant the whole pool on this host, or
  // parallelize a job that needs more than half the usable memory.
  fs.writeFileSync(host,JSON.stringify({...normal,cores:4,cpu_pct:0,ram_mib:16384,available_mib:16384}));
  fs.writeFileSync(config,'{"workers":4}');
  const workers = ['--max-wait','500ms','--','/usr/bin/printenv','DEVQ_WORKERS'];
  for (const [min,mib] of [[3,128],[2,9000]]) {
    register([{command:'printenv',budget:{min,max:min,mib}}]);
    run(workers,64);
    assert.equal(status().waiting.length,0);
    assert.equal(run(['--budget',`${min}:${min}:${mib}`,...workers]),String(min));
  }
  register([{command:'printenv',budget:{min:2,max:2,mib:128}}]);
  assert.equal(run(workers),'2');
  fs.unlinkSync(config);
  fs.unlinkSync(suite);
  fs.writeFileSync(host,JSON.stringify(busy));
  const live=start(['--lock','cancelled',...holder]);
  await until(()=>status().active[0]?.child);
  live.proc.kill('SIGTERM');
  assert.equal((await live.done)[0],143);
  run([...lock('cancelled'),...command]);
  run(['profile','switch','--pool','browser=3']);
  run(['--quota','browser=3',...command]);
  if(local) {
    run(command,64,local);
    run(['profile','switch','--pool','browser=2'],0,local);
    run(command,64);
    run(['why',...command],64);
    run(['profile','switch','--pool','browser=2']);
  }
  // No gate notification is emitted on SIGKILL. An already sleeping peer
  // must re-evaluate after both the owner and its recorded child are gone.
  const signal = path.join(root,'release-child');
  const owner = start([...lock('crash'), '--',process.execPath,'-e',
    "const t=setInterval(()=>{if(require('fs').existsSync(process.argv[1])) clearInterval(t)},15); setTimeout(()=>process.exit(3),8000).unref()", signal]);
  await until(()=>status().active[0]?.child);
  const peer = start([...lock('crash'),'--max-wait','3s',...command]);
  await until(()=>status().waiting.length===1);
  owner.proc.kill('SIGKILL');
  await owner.done;
  assert.equal(status().waiting.length,1);
  fs.writeFileSync(signal,'');
  assert.equal((await peer.done)[0],0);
  const child = start([...lock('abandoned'),'--','/bin/sleep','0.6']);
  await until(()=>status().active[0]?.child);
  child.proc.kill('SIGKILL');
  await child.done;
  run([...lock('abandoned'),'--max-wait','75ms',...command],124);
  run([...lock('unrelated'),...command]);
  await delay(700);
  run([...lock('abandoned'),'--max-wait','500ms',...command]);
  assert.deepEqual(status().active,[]);
  const ledger = path.join(root,'devq-profile','state.json');
  // Simulate loss before fork, then after the PID write but before parent binding.
  for (const pid of [null,0,process.pid,2147483647]) {
    const state=JSON.parse(fs.readFileSync(ledger));
    const id=++state.revision;
    state.active.push({id,owner:{pid:2147483647,start:[0,0]},handoff:true,
      plan:why,workers:0,child:null,bypass:0,reason:'running'});
    const receipt=path.join(root,'devq-profile','launch-'+id);
    if(pid!==null){
      const bytes=Buffer.alloc(12);
      bytes.writeInt32LE(pid);
      bytes.writeBigUInt64LE(0xffff_ffff_ffff_ffffn,4);
      fs.writeFileSync(receipt,pid===0?bytes.subarray(0,11):bytes,{mode:0o600});
    }
    fs.writeFileSync(ledger,JSON.stringify(state));
    if(pid===process.pid){
      run([...lock('device:a'),'--max-wait','60ms',...command],124);
      run(['profile','resolve',String(id),'--confirmed-stopped'],64);
      run(['profile','resolve',String(id),'--confirmed-stopped'],64,copy);
      run(['profile','switch'],64,copy);
      // Reuse the live PID but place the handoff before this process was born.
      const earlier=fs.readFileSync(receipt);
      earlier.writeBigUInt64LE(1n,4);
      fs.writeFileSync(receipt,earlier);
    }
    run([...lock('device:a'),'--max-wait','500ms',...command]);
    assert(!fs.existsSync(receipt));
  }
  // An unmarked record has no handoff proof and requires manual resolution.
  const data=JSON.parse(fs.readFileSync(ledger));
  data.active.push({id:++data.revision,owner:{pid:2147483647,start:[0,0]},
    plan:why,workers:0,child:null,bypass:0,reason:'running'});
  fs.writeFileSync(ledger,JSON.stringify(data));
  run([...lock('device:a'),'--max-wait','50ms',...command],124);
  // An upgrade can replace the original executable before recovery.
  run(['profile','switch'],64,copy);
  run(['profile','resolve',String(data.revision),'--confirmed-stopped'],0,copy);
  run(['why',...command],64,copy);
  run(['profile','resolve',String(data.revision),'--confirmed-stopped'],64);
  run([...lock('device:a'),...command]);
  fs.writeFileSync(host,JSON.stringify({...normal,memory:null,swapouts:256}));
  run(['--max-wait','100ms',...command],124);
  run(['--single','--max-wait','100ms',...command],124);
  run([...lock('still-light'),...command]);
  const abandoned=JSON.parse(fs.readFileSync(ledger));
  abandoned.waiting.push({...data.active[0],id:++abandoned.revision,reason:'locked'});
  fs.writeFileSync(ledger,JSON.stringify(abandoned));
  run(['profile','switch'],0,copy);
  run(['profile','switch']);
  assert.deepEqual(status().waiting,[]);
  fs.writeFileSync(ledger,'corrupt');
  run(['--hook'],64);
  run([...lock('other'),...command],64);
  assert.equal(fs.readFileSync(ledger,'utf8'),'corrupt');
  console.log('foreground admission, ownership, interruption and recovery passed');
} finally {
  fs.rmSync(root,{recursive:true,force:true});
}
