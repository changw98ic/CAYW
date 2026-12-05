import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes, createHash} from 'node:crypto';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';

const graphRequest = `子会话还要设计并实跑本次月结的 Trace 模块架构图。由你根据项目决定模块名、节点及连线。用图包住实际验收操作，例如读取输入或核对交付文件，并在另一个模块的节点实际调用 test.run {profile:"rust-tests"}。至少两个不同模块之间要有实际执行的连线。
按 execute_code 的 action=exec_graph 工具规范提交 plan。把上述 test.run 调用写在负责测试的节点 source 里，由该节点在图执行时发起。若执行等审批或主动暂停，处理后等待原执行。`;

export async function checkRoutedMonthClose({page, context, rpc, ready, workspace, binDir, caywHome, work,
  out, record, grade, until, selectModel, secrets, modelId, resume}) {
  const catalog = await rpc('client.workspaces.list');
  const main = catalog.workspaces.find(entry => entry.main_session);
  const target = catalog.workspaces.find(entry => entry.path === workspace);
  assert(main && target && main.id !== target.id);
  const inWorkspace = (id, method, params) => rpc(method, params, id);
  const mainRpc = (method, params) => inWorkspace(main.id, method, params);
  const targetRpc = (method, params) => inWorkspace(target.id, method, params);
  const urls = id => `${ready.url}#workspace=${encodeURIComponent(id)}`;
  // The page opens and registers the selected workspace with the WebUI gateway.
  // Wait for it before using a scoped RPC from the test driver.
  await page.locator('#workspace-choice').selectOption(main.id);
  await page.locator('#switch-workspace').click();
  await page.waitForURL(urls(main.id));
  const [owner] = await mainRpc('session.list');
  assert(owner);
  const targetSessions = await targetRpc('session.list');
  if (resume) {
    assert.equal(owner.id, resume.main.session.id);
    assert(targetSessions.some(session => session.id === resume.child.session.id));
  } else {
    assert.deepEqual(targetSessions, []);
  }
  await selectModel(main.id);
  await selectModel(target.id);
  const traceProcesses = [];
  const ipcToken = (await readFile(resolve(caywHome, 'ipc.token'), 'utf8')).trim();
  let childId, workId;
  const graphChecks = {};
  const deliveryChecks = {};
  function visibleReply(tab, session) {
    const reply = session.messages.findLast(message => message.role === 'assistant');
    const text = reply?.content.filter(part => part.type === 'text').map(part => part.text).join('').trim();
    assert(text, `Session ${session.id} has no final reply`);
    return tab.locator('#messages article.message.assistant .body').last().filter({hasText: text});
  }
  const known = {main: new Set(), child: new Set()};
  const events = async (call, id, cursor) => {
    const all = [];
    let after = 0;
    while (after < cursor) {
      const rows = await call('session.events', {session_id: id, after});
      assert(rows.length);
      for (const row of rows) {
        if (row.cursor > cursor) break;
        assert.equal(row.cursor, ++after);
        all.push(row);
      }
    }
    return all;
  };
  const terminal = (call, id, taskId) => until('routed task', async () =>
    (await call('session.tasks', {session_id: id})).find(task => task.id === taskId),
  t => t && !t.holds_slot && ['completed', 'failed', 'cancelled', 'interrupted', 'outcome_unknown'].includes(t.state), Infinity);
  async function openSession(tab, id, session) {
    if (tab.url() !== urls(id)) await tab.goto(urls(id));
    const option = tab.locator(`#session-list button[data-session-id="${session.id}"]`);
    const heading = tab.getByRole('heading', {name: session.label, exact: true});
    await heading.or(option).first().waitFor();
    if (!await heading.isVisible()) await option.click();
    await heading.waitFor();
  }
  async function startTrace(entry, sid, name) {
    const token = randomBytes(32).toString('hex');
    secrets.add(token);
    const process = spawn(resolve(binDir, 'cayw-trace-debug'), ['--workspace-id', entry.id,
      '--workspace', entry.path, '--session', sid, '--store', resolve(out, `${name}-trace.sqlite`)], {
      env: {CAYW_IPC_ADDR: ready.client, CAYW_IPC_TOKEN: ipcToken, CAYW_TRACE_WEB_TOKEN: token},
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    traceProcesses.push(process);
    let stderr = '';
    process.stderr.on('data', bytes => { stderr += bytes; });
    const input = createInterface({input: process.stdout});
    let info;
    try {
      const line = await Promise.race([once(input, 'line'), once(process, 'exit').then(() => {throw Error(stderr);})]);
      info = JSON.parse(line[0]);
    } finally { input.close(); }
    const tab = await context.newPage();
    await tab.goto(info.web_url);
    await tab.locator('#web-token').fill(token);
    await tab.locator('#login-button').click();
    await tab.locator('#workspace').waitFor();
    return {tab, info, token};
  }
  async function verifyTrace(trace, sid, row, name) {
    assert(row);
    const observed = await until(`${name} trace event`, async () => {
      const res = await fetch(`${trace.info.web_url}api/events/${sid}/${row.cursor}`, {headers: {Authorization: `Bearer ${trace.token}`}});
      if (res.status === 404) return null;
      assert(res.ok, `Trace response ${res.status}`);
      return res.json();
    }, value => value !== null);
    assert.deepEqual(observed.event?.cursor === undefined ? observed : observed.event, row);
    await record(`${name}-trace-event`, observed);
  }
  async function verifyModuleGraph(trace, sessionId, taskId, rows, phase) {
    const graphRows = rows.filter(({event}) => event.type === 'host' && event.kind === 'trace_node'
      && event.data.task_id === taskId);
    const envelope = row => row.event.data.entry.output.value.trace;
    const launches = rows.flatMap(({event, cursor}) => event.type === 'agent'
      && event.event.type === 'tool_execution_start'
      && event.event.call.name === 'execute_code' && event.event.call.arguments.action === 'exec_graph'
      ? [{call: event.event.call, cursor}] : []);
    for (const manifest of graphRows.filter(row => envelope(row).kind === 'manifest')) {
      const {execution_id: executionId, parent_call_id: parentCallId} = manifest.event.data;
      const plan = envelope(manifest).plan;
      const launch = launches.find(({call}) => call.id === parentCallId);
      if (!launch) continue;
      const steps = graphRows.filter(row => row.event.data.execution_id === executionId
        && ['started', 'completed'].includes(envelope(row).kind));
      const test = rows.find(({event}) => event.type === 'capability_settled'
        && event.call.key.execution_id === executionId && event.call.name === 'test.run'
        && event.call.arguments.profile === 'rust-tests' && event.call.outcome.type === 'completed'
        && event.call.outcome.result.exit_code === 0 && event.call.outcome.result.output_complete);
      if (!test) continue;
      const start = steps.findLast(row => row.cursor < test.cursor);
      const step = steps.find(row => row.cursor > test.cursor);
      assert(start && step && envelope(start).kind === 'started' && envelope(step).kind === 'completed'
        && envelope(start).node_id === envelope(step).node_id, 'Rust test did not run inside a recorded graph node');
      const node = plan.nodes.find(item => item.id === envelope(step).node_id);
      assert(node);
      await verifyTrace(trace, sessionId, test, `${phase}-graph-test`);
      await verifyTrace(trace, sessionId, step, `${phase}-graph-node`);
      const {tab} = trace;
      await tab.locator(`#project-select option[value=${JSON.stringify(executionId)}]`).waitFor({state: 'attached'});
      await tab.locator('#project-select').selectOption(executionId);
      await tab.locator('#module-graph svg .g-edge-label.is-active-label').first().waitFor();
      await tab.locator(`#module-graph svg .g-module[data-module=${JSON.stringify(node.module)}]`).click();
      await tab.locator(`#node-graph svg .g-node[data-node-id=${JSON.stringify(node.id)}]`).click();
      await tab.locator('#node-heading code').filter({hasText: node.id}).waitFor();
      await tab.screenshot({path: resolve(out, `${phase}-child-module-graph.png`)});
      await record(`${phase}-child-module-graph`, {execution_id: executionId, task_id: taskId,
        launch_cursor: launch.cursor, test_cursor: test.cursor, node_cursor: step.cursor, plan});
      return true;
    }
    await record(`${phase}-module-graph-gap`, {graph_launches: launches.length, graph_events: graphRows.length});
    return false;
  }
  try {
    await openSession(page, main.id, owner);
    const mainTrace = await startTrace(main, owner.id, 'main');
    let childTrace;
    const phases = [['initial', 'browser-prompt.txt'], ['correction', 'correction-prompt.txt']];
    if (resume) {
      childId = resume.child.session.id;
      workId = resume.child.task.work_id;
      assert(workId && resume.main.task.id && resume.child.task.id);
      known.main.add(resume.main.task.id);
      known.child.add(resume.child.task.id);
      const originalMain = await mainRpc('session.tasks', {session_id: owner.id});
      const originalChild = await targetRpc('session.tasks', {session_id: childId});
      assert(originalMain.some(task => task.id === resume.main.task.id && task.state === 'completed'));
      assert.deepEqual(originalChild.map(task => task.id), [...known.child]);
      assert.equal(originalChild[0].state, 'completed');
      assert.equal(originalChild[0].work_id, workId);
      childTrace = await startTrace(target, childId, 'child');
      phases.shift();
    }
    for (const [phase, file] of phases) {
      const detail = await readFile(resolve(work, 'review', file), 'utf8');
      const instruction = phase === 'initial'
        ? '用 work.create 和 work.session.create 创建工作项及目标工作区的子会话。'
        : `复用工作项 ${workId} 和子会话 ${childId}。`;
      await page.locator('#prompt').fill(`在登记的工作区 ${target.id} 执行下面的月结任务。你是主会话，负责派工，不直接读写目标源码。先调用 work.list。${instruction}用 work.dispatch 把完整要求发给子会话，派发后用 work.tasks 读取状态并汇报。不要重复派工。\n\n${detail}\n\n${graphRequest}`);
      const [submitted] = await Promise.all([
        page.waitForResponse(response => {
          if (!response.url().endsWith('/api/rpc') || response.request().method() !== 'POST') return false;
          return response.request().postDataJSON()?.method === 'task.enqueue';
        }),
        page.locator('#send-button').click(),
      ]);
      const admission = await submitted.json();
      assert(admission.result?.id && admission.result.session_id === owner.id, JSON.stringify(admission));
      const parentTask = await terminal(mainRpc, owner.id, admission.result.id);
      assert(!known.main.has(parentTask.id));
      known.main.add(parentTask.id);
      const parentState = await mainRpc('session.get', {session_id: owner.id});
      const parentEvents = await events(mainRpc, owner.id, parentState.cursor);
      await record(`${phase}-main`, {task: parentTask, session: parentState, events: parentEvents});
      assert.equal(parentTask.state, 'completed');
      await visibleReply(page, parentState).waitFor();
      await page.screenshot({path: resolve(out, `${phase}-main.png`)});
      const dispatches = parentEvents.filter(({event}) => event.type === 'capability_settled' && event.call.task_id === parentTask.id
        && event.call.name === 'work.dispatch' && event.call.outcome.type === 'completed');
      assert.equal(dispatches.length, 1, `${phase}: expected one completed dispatch`);
      const [dispatch] = dispatches;
      await verifyTrace(mainTrace, owner.id, dispatch, `${phase}-main`);
      const routed = dispatch.event.call.outcome.result.dispatch;
      assert.equal(routed.workspace, target.id);
      if (childId) { assert.equal(routed.session_id, childId); assert.equal(routed.work_id, workId); }
      else { childId = routed.session_id; workId = routed.work_id; childTrace = await startTrace(target, childId, 'child'); }
      const childTask = await terminal(targetRpc, childId, routed.task_id);
      assert(!known.child.has(childTask.id));
      known.child.add(childTask.id);
      assert.equal(childTask.work_id, workId);
      const childState = await targetRpc('session.get', {session_id: childId});
      const childEvents = await events(targetRpc, childId, childState.cursor);
      await record(`${phase}-child`, {task: childTask, session: childState, events: childEvents});
      assert.equal(childTask.state, 'completed');
      const childTab = await context.newPage();
      await openSession(childTab, target.id, childState);
      await visibleReply(childTab, childState).waitFor();
      await childTab.screenshot({path: resolve(out, `${phase}-child.png`)});
      await childTab.reload();
      await visibleReply(childTab, childState).waitFor();
      await childTab.close();
      const test = childEvents.find(({event}) => event.type === 'capability_settled' && event.call.task_id === childTask.id
        && event.call.name === 'test.run' && event.call.outcome.type === 'completed'
        && event.call.outcome.result.exit_code === 0 && event.call.outcome.result.output_complete);
      await verifyTrace(childTrace, childId, test, `${phase}-child`);
      if (phase === 'initial') {
        const {tab} = childTrace;
        await tab.locator('#source-graph-path').fill('src/lib.rs');
        await tab.getByRole('button', {name: '加载 Rust 文件'}).click();
        const option = tab.locator('#source-graph-function option').filter({hasText: /^apply ·/});
        await option.waitFor({state: 'attached'});
        await tab.locator('#source-graph-function').selectOption(await option.getAttribute('value'));
        const nodes = tab.locator('#source-graph-diagram svg .g-node');
        await nodes.first().waitFor();
        await nodes.nth(1).click();
        const location = await tab.locator('#source-graph-location').textContent();
        const hash = createHash('sha256').update(await readFile(resolve(workspace, 'src/lib.rs'))).digest('hex');
        assert(location.includes(`SHA-256 ${hash}`) && location.startsWith('src/lib.rs:'));
        await tab.screenshot({path: resolve(out, 'child-source-graph.png')});
        await record('child-source-graph', {location, nodes: await nodes.count(), model: modelId});
      }
      graphChecks[phase] = await verifyModuleGraph(childTrace, childId, childTask.id, childEvents, phase);
      deliveryChecks[phase] = grade(phase);
    }
    const latestMain = await mainRpc('session.get', {session_id: owner.id});
    await page.reload();
    await visibleReply(page, latestMain).waitFor();
    const mainTasks = await mainRpc('session.tasks', {session_id: owner.id});
    assert([...known.main].every(id => mainTasks.some(task => task.id === id && task.state === 'completed')));
    assert.deepEqual(new Set((await targetRpc('session.tasks', {session_id: childId})).map(t => t.id)), known.child);
    return {main_session_id: owner.id, child_session_id: childId, work_id: workId,
      module_graph_verified: Object.values(graphChecks).every(Boolean),
      module_graph_by_phase: graphChecks, delivery_by_phase: deliveryChecks};
  } finally {
    await Promise.all(traceProcesses.map(async process => {
      if (process.exitCode !== null || process.signalCode !== null) return;
      const stopped = once(process, 'exit'); process.kill('SIGINT'); await stopped;
    }));
  }
}
