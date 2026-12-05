import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';

export async function checkMonthCloseBrowser({page, rpc, sessionId, work, record, grade, until, screenshot}) {
  const params = {session_id: sessionId};
  let after = (await rpc('session.get', params)).cursor;
  const knownTasks = new Set();
  const turns = [];
  const assistant = page.locator('#messages article.message.assistant .body');

  for (const [phase, promptName] of [['initial', 'browser-prompt.txt'], ['correction', 'correction-prompt.txt']]) {
    const prior = await rpc('session.get', params);
    const prompt = await readFile(resolve(work, 'review', promptName), 'utf8');
    await page.locator('#prompt').fill(prompt);
    await page.locator('#send-button').click();
    // The smoke test's wait is not an execution deadline for a coding task.
    const task = await until(`${phase} task`, async () => {
      const tasks = await rpc('session.tasks', params);
      const fresh = tasks.filter(task => !knownTasks.has(task.id));
      assert(fresh.length <= 1, `${phase} submitted more than once`);
      return fresh[0] ?? null;
    }, task => task !== null && !task.holds_slot && !['queued', 'running', 'waiting_approval'].includes(task.state), Infinity);
    const snapshot = await rpc('session.get', params);
    const events = [];
    while (after < snapshot.cursor) {
      const batch = await rpc('session.events', {...params, after});
      assert(batch.length > 0, `Missing durable events after ${after}`);
      for (const event of batch) {
        if (event.cursor > snapshot.cursor) break;
        assert.equal(event.cursor, after + 1);
        after = event.cursor;
        events.push(event);
      }
    }
    await record(`${phase}-runtime-result`, {task, snapshot, events});
    assert.equal(task.state, 'completed');
    assert.equal(snapshot.state, 'idle');
    for (const key of ['pending_approvals', 'unresolved_calls', 'unresolved_capabilities']) {
      assert.equal(snapshot[key].length, 0, key);
    }
    const testRuns = events.map(row => row.event).filter(event => (
      event.type === 'capability_settled' && event.call.task_id === task.id
      && event.call.name === 'test.run' && event.call.arguments.profile === 'rust-tests'
    ));
    assert(testRuns.some(({call: {outcome}}) => outcome.type === 'completed'
      && outcome.result.success && outcome.result.output_complete && outcome.result.exit_code === 0),
    `${phase}: model did not complete a successful Rust test run`);
    const final = snapshot.messages.slice(prior.messages.length).at(-1);
    assert.equal(final.role, 'assistant');
    const text = final.content.filter(part => part.type === 'text').map(part => part.text).join('').trim();
    assert(text, `${phase}: no final answer`);
    // Use the Runtime's actual answer, not a fake success marker in the prompt.
    const lead = text.split(/\s+/u)[0];
    await assistant.last().filter({hasText: lead}).waitFor();
    await screenshot(`${phase}-conversation`);
    grade(phase);
    knownTasks.add(task.id);
    turns.push({phase, task_id: task.id, lead});
  }

  await page.reload();
  await page.getByRole('heading', {name: 'Live browser E2E', exact: true}).waitFor();
  await assistant.last().filter({hasText: turns.at(-1).lead}).waitFor();
  assert.deepEqual(new Set((await rpc('session.tasks', params)).map(task => task.id)), knownTasks);
  return {turns, overview: await rpc('session.context_overview', params)};
}
