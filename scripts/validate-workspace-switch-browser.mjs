// Registered local workspaces, actual gateway/Runtime, and an in-flight browser
// task. No screenshots are exported; no external model or real keys are used.
// CAYW_PLAYWRIGHT_MODULE=/absolute/playwright/index.mjs CAYW_CHROMIUM=/path/chromium
// node scripts/validate-workspace-switch-browser.mjs BIN_DIRECTORY NEW_EVIDENCE_DIR
import assert from 'node:assert/strict';
import {spawn, execFileSync} from 'node:child_process';
import {createServer} from 'node:http';
import {mkdir, writeFile} from 'node:fs/promises';
import {resolve, join} from 'node:path';
import {createInterface} from 'node:readline';
import {once} from 'node:events';
import {setTimeout as delay} from 'node:timers/promises';
const bin = resolve(process.argv[2]); const out = resolve(process.argv[3]);
await mkdir(out); const home = join(out,'home'); await mkdir(home,{mode:0o700});
const roots = Object.fromEntries(['A','B','C'].map(name=>[name,join(out,name)]));
for (const root of Object.values(roots)) await mkdir(root);
const env = {PATH:process.env.PATH,HOME:home,CAYW_HOME:join(home,'cayw')};
for (const root of Object.values(roots)) execFileSync(join(bin,'cayw'),['init','--workspace',root],{env,stdio:'pipe'});
const children = []; const logs = [];
async function launch(args) {
  const child = spawn(join(bin,'cayw'),args,{env,stdio:['ignore','pipe','pipe'],detached:true}); children.push(child);
  let stderr = ''; child.stderr.on('data', bytes=>{stderr+=bytes}); logs.push(()=>stderr);
  const lines = createInterface({input:child.stdout});
  const [line] = await Promise.race([
    once(lines,'line'),
    once(child,'exit').then(([code])=>{throw new Error(`startup exited ${code}: ${stderr}`)}),
    new Promise((_,reject)=>setTimeout(()=>reject(new Error(`readiness timeout: ${stderr}`)),40000).unref()),
  ]);
  return {child,ready:JSON.parse(line)};
}
async function stop(child) { if(child.exitCode===null){ child.kill('SIGINT'); const [code]=await once(child,'exit');assert.equal(code,0); } }
async function until(fn) { const deadline=Date.now()+30000; while(true){const result=await fn();if(result)return result;assert(Date.now()<deadline,'state transition timed out');await delay(30);} }
const {chromium} = await import(process.env.CAYW_PLAYWRIGHT_MODULE || 'playwright');
let browser; const checks=[]; const receipts={};
let providerRequests=0;
// Hold the synthetic model response until shutdown. The real Runtime must be
// executing the original task before we switch; no approval policy is involved.
const provider=createServer((request,response)=>{
  if(request.method!=='POST' || request.url!=='/v1/chat/completions') {
    response.writeHead(404).end();
    return;
  }
  request.on('end',()=>{providerRequests++;});
  request.resume();
});
try {
  provider.listen(0,'127.0.0.1');
  await once(provider,'listening');
  await writeFile(join(env.CAYW_HOME,'models.json'),JSON.stringify({
    default:'switch-fixture',
    models:{'switch-fixture':{service:'openai',api:'chat_completions',id:'switch-fixture',
      base_url:`http://127.0.0.1:${provider.address().port}/v1`,api_version:'v1',max_output_tokens:1024}},
  }),{mode:0o600,flag:'wx'});
  const app = await launch(['start','--ui','web','--no-open','--workspace',roots.A]);
  async function rpc(method,params={},workspace_id='local',good=true) {
    const response=await fetch(app.ready.url+'api/rpc',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({method,params,workspace_id})});
    const body=await response.json();
    if(good){assert(response.ok,JSON.stringify(body));assert('result' in body);return body.result;}
    assert(body.error,JSON.stringify(body));return body.error;
  }
  const catalog=await rpc('client.workspaces.list');
  const id = name=>catalog.workspaces.find(item=>item.path===roots[name]).id;
  assert.equal(id('A'),'local');
  assert.equal((await rpc('client.workspaces.open',{id:'/unregistered/arbitrary/path'},'local',false)).outcome_unknown,false);
  assert.equal((await rpc('client.workspaces.open',{id:'local',path:'/etc'},'local',false)).outcome_unknown,false);
  checks.push('only registered opaque IDs accepted; arbitrary paths/extra fields rejected');
  browser=await chromium.launch({headless:true,...(process.env.CAYW_CHROMIUM?{executablePath:process.env.CAYW_CHROMIUM}:{})});
  const page=await browser.newPage({viewport:{width:1280,height:900}});const errors=[];const requests=[];
  page.on('pageerror',e=>errors.push(e.message));
  page.on('request',request=>{if(request.url().endsWith('/api/rpc')){const body=request.postDataJSON();requests.push({method:body.method,workspace_id:body.workspace_id,session_id:body.params.session_id,task_id:body.params.task_id});}});
  await page.goto(app.ready.url);
  await page.locator('#workspace-choice option').filter({hasText:roots.B}).waitFor({state:'attached'});
  for (const id of ['wb-editor','wb-trace','optional-tools-status','session-device','open-settings','event-log','panel-sidebar']) {
    assert.equal(await page.locator(`#${id}`).count(), 0, `${id} is not on the conversation page`);
  }
  checks.push('conversation page has no editor, trace, settings, or event log');
  await page.locator('#session-label').fill('A in-flight');await page.locator('#create-button').click();
  await page.locator('#session-title').filter({hasText:'A in-flight'}).waitFor();
  const prompt='Keep the original task running during workspace switch';
  await page.locator('#prompt').fill(prompt);await page.locator('#send-button').click();
  const aSession=(await until(async()=>{const list=await rpc('session.list');return list.find(s=>s.label==='A in-flight');})).id;
  await until(()=>providerRequests>0);
  const [aTask]=await rpc('session.tasks',{session_id:aSession});
  assert.equal(aTask.state,'running');
  receipts.original_task={id:aTask.id,worker_id:aTask.worker_id,attempt_id:aTask.attempt_id,fence:aTask.fence};
  await page.locator('#workspace-choice').selectOption(id('B'));await page.locator('#switch-workspace').click();
  await page.locator('#workspace-switch-status').filter({hasText:roots.B}).waitFor();
  assert.deepEqual(await rpc('session.list',{},id('B')),[]);
  const aAfter=await rpc('task.get',{task_id:aTask.id});
  for(const key of ['id','worker_id','attempt_id','fence']) assert.equal(aAfter[key],aTask[key]);
  assert.equal(aAfter.state,aTask.state);assert.equal(aAfter.cancel_requested,false);
  assert.equal((await rpc('session.get',{session_id:aSession},id('B'),false)).code,'workspace_mismatch');
  assert.equal((await rpc('task.resume',{task_id:aTask.id},id('B'),false)).code,'workspace_mismatch');
  const reusedB=await rpc('client.workspaces.open',{id:id('B')});
  assert.equal(reusedB.reused,true);assert.equal(reusedB.id,id('B'));assert(!('ipc_addr' in reusedB));
  checks.push('switch A to Client-routed B keeps original running Task/Attempt/fence and request; repeat open reuses runtime; cross-workspace requests rejected');
  await page.locator('#session-label').fill('B isolated');await page.locator('#create-button').click();
  await page.locator('#session-title').filter({hasText:'B isolated'}).waitFor();
  assert.equal((await rpc('session.list',{},id('B'))).length,1);
  assert.equal((await rpc('session.list')).length,1);
  await page.locator('#workspace-choice').selectOption('local');await page.locator('#switch-workspace').click();
  await page.locator('#workspace-switch-status').filter({hasText:roots.A}).waitFor();
  await page.locator('#session-title').filter({hasText:'A in-flight'}).waitFor();
  await page.locator('#messages .user').filter({hasText:prompt}).waitFor();
  assert.deepEqual(requests.filter(r=>r.method==='task.resume'),[
    {method:'task.resume',workspace_id:'local',session_id:undefined,task_id:aTask.id},
  ],'switching does not replay or replace resume');
  assert.equal(providerRequests,1,'switching does not replay the model request');
  await page.locator('#cancel-button').click();
  const terminal = await until(async()=>{const task=await rpc('task.get',{task_id:aTask.id});return ['failed','cancelled','completed','interrupted','outcome_unknown'].includes(task.state) ? task : null;});
  assert.equal(terminal.state,'cancelled'); receipts.cancelled_task_state = terminal.state;
  assert.deepEqual(requests.filter(r=>r.method==='session.cancel'),[
    {method:'session.cancel',workspace_id:'local',session_id:aSession,task_id:aTask.id},
  ]);
  checks.push('switch back restores the original conversation; the original running task is not replayed and can be cancelled');
  await page.locator('#workspace-choice').selectOption(id('C'));await page.locator('#switch-workspace').click();
  await page.locator('#workspace-switch-status').filter({hasText:roots.C}).waitFor();
  const reusedC=await rpc('client.workspaces.open',{id:id('C')});assert(reusedC.reused);assert.equal(reusedC.id,id('C'));assert(!('ipc_addr' in reusedC));
  checks.push('browser switches to Client-routed C and reuses its Runtime without a workspace connection endpoint');
  assert.deepEqual(errors,[]);
  await browser.close();browser=null;await stop(app.child);
  for (const name of ['B','C']) {
    let stopped = false;
    try { execFileSync(join(bin,'cayw'),['models','list','--workspace',roots[name]],{env,stdio:'pipe',encoding:'utf8',timeout:30000}); }
    catch(error) { assert(error.status !== 0); assert.match(String(error.stderr),/no local Client is running/); stopped=true; }
    assert(stopped,`managed ${name} unexpectedly remained connectable`);
  }
  checks.push('unique Client shutdown removes every managed workspace Runtime and leaves no per-workspace connection');
  const report={passed:true,platform:process.platform,checks,receipts};
  await writeFile(join(out,'summary.json'),JSON.stringify(report,null,2)+'\n');console.log(JSON.stringify(report));
} finally {
  await browser?.close();
  try {
    for(const child of children.reverse())await stop(child);
  } finally {
    const closed=new Promise(accept=>provider.close(accept));
    provider.closeAllConnections();
    await closed;
    await writeFile(join(out,'process.stderr'),logs.map(read=>read()).join('\n'));
  }
}
