import assert from 'node:assert/strict';
import {mkdtemp, mkdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import {checkMonthCloseBrowser} from './validate-month-close-browser.mjs';

async function fixture(t, {missingSecondTest = false} = {}) {
  const work = await mkdtemp(join(tmpdir(), 'cayw-month-close-browser-'));
  t.after(() => rm(work, {recursive: true}));
  await mkdir(join(work, 'review'));
  await writeFile(join(work, 'review/browser-prompt.txt'), 'initial prompt');
  await writeFile(join(work, 'review/correction-prompt.txt'), 'correction prompt');
  const tasks = [], messages = [], events = [], grades = [], submissions = [], records = [];
  let draft;
  const reply = {last: () => reply, filter: () => reply, waitFor: async () => {}};
  const page = {
    locator: selector => {
      if (selector === '#prompt') return {fill: async text => { draft = text; }};
      if (selector !== '#send-button') return reply;
      return {click: async () => {
        submissions.push(draft);
        const id = `task-${tasks.length + 1}`;
        tasks.push({id, state: 'completed', holds_slot: false});
        messages.push({role: 'user', content: draft});
        messages.push({role: 'assistant', content: [{type: 'text', text: `Delivered ${id}`}]});
        if (!(missingSecondTest && tasks.length === 2)) events.push({cursor: events.length + 1,
          event: {type: 'capability_settled', call: {task_id: id, name: 'test.run', arguments: {profile: 'rust-tests'},
            outcome: {type: 'completed', result: {success: true, output_complete: true, exit_code: 0}}}}});
      }};
    },
    reload: async () => {},
    getByRole: () => reply,
  };
  const rpc = async (method, {session_id, after}) => {
    assert.equal(session_id, 'session');
    switch (method) {
      case 'session.tasks': return [...tasks];
      case 'session.get': return {cursor: events.length, state: 'idle', messages: [...messages],
        pending_approvals: [], unresolved_calls: [], unresolved_capabilities: []};
      case 'session.events': return events.filter(event => event.cursor > after).slice(0, 1);
      case 'session.context_overview': return {request_count: 4};
      default: assert.fail(method);
    }
  };
  return {grades, submissions, records, args: {page, rpc, sessionId: 'session', work,
    until: async (label, read, accept) => { const value = await read(); assert(accept(value), label); return value; },
    grade: phase => grades.push(phase), screenshot: async () => {},
    record: async name => records.push(name)}};
}

test('grades the first delivery before sending the correction in the same session', async t => {
  const {grades, submissions, records, args} = await fixture(t);
  args.grade = phase => { if (phase === 'initial') assert.equal(submissions.length, 1); grades.push(phase); };
  const result = await checkMonthCloseBrowser(args);
  assert.deepEqual(submissions, ['initial prompt', 'correction prompt']);
  assert.deepEqual(grades, ['initial', 'correction']);
  assert.deepEqual(records, ['initial-runtime-result', 'correction-runtime-result']);
  assert.deepEqual(result.turns.map(turn => turn.task_id), ['task-1', 'task-2']);
});

test('does not count the first successful test run as evidence for correction', async t => {
  const {grades, args} = await fixture(t, {missingSecondTest: true});
  await assert.rejects(checkMonthCloseBrowser(args), /correction: model did not complete/);
  assert.deepEqual(grades, ['initial']);
});
