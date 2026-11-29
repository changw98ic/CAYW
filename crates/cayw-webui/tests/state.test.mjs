import test from 'node:test';
import assert from 'node:assert/strict';
import { createView, applySnapshot, consumeEvents, sessionBlocked, sessionRunning, messageText, messagePresentation, beginWrite, finishWrite, terminalReadCursor, consumeTerminalRead, canFork, stateLabel } from '../assets/app.js';

const snapshot = (extra = {}) => ({ id: 's1', label: '测试', messages: [], cursor: 10, state: 'idle', pending_approvals: [], executions: [], unresolved_calls: [], ...extra });
const initial = (extra = {}) => applySnapshot(createView('s1'), snapshot(extra), true);

test('snapshot refresh does not skip events that have not been consumed', () => {
  let view = initial();
  view = applySnapshot(view, snapshot({ cursor: 18, messages: [{ role: 'user', content: [{ type: 'text', text: '你好' }] }] }));
  assert.equal(view.cursor, 10);
  assert.equal(messageText(view.snapshot.messages[0]), '你好');
  view = consumeEvents(view, [{ cursor: 11, event: { type: 'message_update', event: {type:'text_end',index:0,partial:{ content: [{ type: 'text', text: '回答' }] }} } }]);
  assert.equal(view.cursor, 11);
  assert.equal(view.liveText, '回答');
});

test('a delayed snapshot cannot replace newer session history or state', () => {
  let view = initial();
  view = applySnapshot(view, snapshot({ cursor: 18, state: 'idle', messages: [{ role: 'assistant', content: '真实终态' }] }));
  view = applySnapshot(view, snapshot({ cursor: 12, state: 'running', messages: [] }));
  assert.equal(view.snapshot.cursor, 18);
  assert.equal(view.snapshot.state, 'idle');
  assert.equal(messageText(view.snapshot.messages[0]), '真实终态');
});

test('duplicate events are ignored and malformed pages leave the original view untouched', () => {
  let view = initial();
  view = consumeEvents(view, [{ cursor: 11, event: { type: 'future_extension', text: '<img onerror=alert(1)>' } }]);
  view = consumeEvents(view, [{ cursor: 11, event: { type: 'future_extension' } }]);
  assert.equal(view.events.length, 1);
  assert.equal(view.liveText, '');
  assert.throws(() => consumeEvents(view, [{ cursor: 12, event: {} }, { cursor: 'bad', event: {} }]));
  assert.equal(view.cursor, 11);
  assert.equal(view.events.length, 1);
});

test('unsafe and decreasing cursors reject the entire page', () => {
  const view = initial();
  assert.throws(() => consumeEvents(view, [{ cursor: 14, event: {} }, { cursor: 13, event: {} }]));
  assert.throws(() => consumeEvents(view, [{ cursor: 9007199254740992, event: {} }]));
  assert.equal(view.cursor, 10);
});

test('history retains every message while rendering uses a page and streams remain complete', () => {
  let view = initial({ messages: Array.from({ length: 900 }, (_, i) => ({ role: 'user', content: [{ type: 'text', text: String(i) }] })) });
  view = consumeEvents(view, Array.from({ length: 900 }, (_, i) => ({ cursor: i + 11, event: { type: 'text_delta', delta: 'x'.repeat(200) } })));
  assert.equal(view.snapshot.messages.length, 900);
  assert.equal(messageText(view.snapshot.messages.at(-1)), '899');
  assert.equal(view.events.length, 120);
  assert.equal(view.liveText.length, 180000);
  assert.equal(view.cursor, 910);
});

test('interrupted tool effects leave a ready session usable while a frozen workflow still explains the fork route', () => {
  const interrupted = snapshot({ unresolved_calls: [{ call: { id: 'c1' }, state: 'outcome_unknown', result: { outcome_unknown: true } }] });
  assert.equal(sessionBlocked(interrupted), '');
  assert.equal(stateLabel(interrupted), '就绪');
  assert.equal(sessionBlocked(snapshot({ needs_reconciliation: true })), '');
  assert.equal(sessionBlocked(snapshot({ state: 'idle', unresolved_calls: [{ id: 'c1' }] })), '');
  assert.match(sessionBlocked(snapshot({ state: 'frozen', workflow_unavailable: true })), /另开/);
});

test('interrupted calls never prevent forking a frozen StrongFlow session', () => {
  const view = initial({ state: 'idle', binding: { plugin: 'strongflow', frozen: true }, unresolved_calls: [{ call: { id: 'c1' }, state: 'outcome_unknown', result: { outcome_unknown: true } }] });
  assert.equal(stateLabel(view.snapshot, view), '已停住');
  assert.match(sessionBlocked(view.snapshot, view), /停住/);
  assert.equal(canFork(view), true);
  assert.equal(canFork({ ...view, activeAttempt: { lease, after: 10, terminal: null } }), false, 'an active attempt still needs its durable terminal');
});

test('an unknown side effect stays distinct from a confirmed interruption', () => {
  const presentation = messagePresentation({ role: 'toolResult', tool_name: 'execute_code', content: [], is_error: true, outcome_unknown: true, structured_content: { status: 'outcome_unknown', outputs: [{ output: { type: 'json', value: { content: 'unconfirmed' } } }] } });
  assert.equal(presentation.status, 'outcome_unknown');
  assert.equal(presentation.title, '结果待核对');
  assert.match(presentation.text, /执行可能已写入/);
  assert.deepEqual(presentation.values, []);
  assert.doesNotMatch(presentation.raw, /宿主|核对|待核对/);
});

test('unfinished known calls keep approval available while their durable attempt is active', () => {
  const awaiting = snapshot({ state:'awaiting_approval', attempt:{attempt_id:'a1'}, unresolved_calls:[{state:'started',execution_started:true,result:null}], pending_approvals:[{id:'approval-1'}] });
  assert.equal(sessionBlocked(awaiting), '');
  assert.equal(sessionRunning(awaiting), true);
  assert.equal(sessionBlocked({...awaiting, unresolved_calls:[{state:'outcome_unknown'}]}), '');
});

test('an active durable attempt blocks sending even before its first running projection', () => {
  assert.equal(sessionRunning(snapshot({ attempt: { session_id:'s1', attempt_id:'a1', worker_id:'w1', fence:1 } })), true);
  assert.equal(sessionRunning(snapshot()), false);
});

test('an unrecognized runtime state never enables a new prompt', () => {
  assert.match(sessionBlocked(snapshot({ state:'future_state' })), /同步/);
  assert.match(sessionBlocked(snapshot({ state:null })), /同步/);
});

test('frozen binding is visible even when runtime returns the durable state as idle', () => {
  assert.match(sessionBlocked(snapshot({ state:'idle', binding:{ plugin:'strongflow', frozen:true } })), /停住/);
});

test('wrapped durable agent updates drive live text and their terminal clears it', () => {
  let view = initial();
  view = consumeEvents(view, [{cursor:11, event:{type:'agent', event:{type:'message_update', event:{type:'text_end',index:0,partial:{content:[{type:'text',text:'逐步回答'}]}}}}}]);
  assert.equal(view.liveText, '逐步回答');
  view = consumeEvents(view, [{cursor:12, event:{type:'agent', event:{type:'agent_end',messages:[]}}}]);
  assert.equal(view.liveText, '');
});

test('a model capacity wait survives attachment and clears when the model starts again', () => {
  const waiting = {role:'assistant', content:[], stop_reason:'pending', retry_after_ms:5000};
  const queued = {role:'assistant', content:[], stop_reason:'pending', error_message:'Waiting for model request capacity'};
  const active = snapshot({state:'running', open_message:waiting});
  let view = initial(active);
  assert.equal(stateLabel(view.snapshot, view), '等待模型名额');
  view = consumeEvents(view, [{cursor:11, event:{type:'agent', event:{type:'message_update', event:{type:'start', message:{content:[], stop_reason:'pending'}}}}}]);
  assert.equal(stateLabel(view.snapshot, view), '运行中');
  view = consumeEvents(view, [{cursor:12, event:{type:'agent', event:{type:'message_update', event:{type:'snapshot', message:queued}}}}]);
  assert.equal(stateLabel(view.snapshot, view), '等待模型名额');
  view = consumeEvents(view, [{cursor:13, event:{type:'agent', event:{type:'message_end', message:{...waiting, stop_reason:'aborted'}}}}]);
  assert.equal(stateLabel(view.snapshot, view), '运行中');
});

test('tool errors and interrupted outcomes are visible even when the content is empty', () => {
  assert.match(messageText({ role: 'toolResult', content: [], is_error: true, outcome_unknown: true }), /中断/);
  assert.doesNotMatch(messageText({ role: 'toolResult', content: [], is_error: true, outcome_unknown: true }), /宿主|核对/);
  assert.match(messageText({ role: 'toolResult', content: [], is_error: true }), /失败/);
});

test('model content remains literal text', () => {
  assert.equal(messageText({ role: 'assistant', content: [{ type: 'text', text: '<script>alert(1)</script>' }] }), '<script>alert(1)</script>');
});

const lease = { session_id:'s1', attempt_id:'a1', worker_id:'w1', fence:1 };
const fact = (cursor, event) => ({ protocol_version:4, session_id:'s1', cursor, timestamp:1, attempt:lease, event });

test('an interrupted call in an idle snapshot never locks the next prompt', () => {
  let view = initial({ state:'idle', cursor:12, unresolved_calls:[{ call:{id:'c1'}, state:'outcome_unknown' }] });
  assert.equal(sessionBlocked(view.snapshot, view), '');
  assert.equal(stateLabel(view.snapshot, view), '就绪');
  view = applySnapshot(view, snapshot({cursor:12}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  view = applySnapshot(view, snapshot({cursor:13}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  view = consumeEvents(view, [fact(13, {type:'reconciled', reconciliation:{call_id:'c1'}})]);
  view = applySnapshot(view, snapshot({cursor:13}));
  assert.equal(sessionBlocked(view.snapshot, view), '', 'a host reconciliation record is audit data, not a lock');
});

test('a known prompt receipt cannot unlock against a read issued before consuming its completion', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = finishWrite(view, 1, null, snapshot({cursor:13}));
  view = applySnapshot(view, snapshot({cursor:13}));
  view = consumeEvents(view, [fact(11,{type:'attempt_started',lease}), fact(13,{type:'attempt_finished',lease})]);
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/);
  view = applySnapshot(view, snapshot({cursor:13}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
});

test('approval terminal releases only that decision so the next approval can be presented', () => {
  let view = initial({state:'awaiting_approval',attempt:lease,pending_approvals:[{id:'p1'}]});
  view = beginWrite(view, 1, 'approval.reply', {approval_id:'p1'});
  view = finishWrite(view, 1);
  view = consumeEvents(view, [fact(11,{type:'approval_decided',approval:{id:'p1',attempt_id:'a1'}})]);
  view = applySnapshot(view,snapshot({cursor:11,state:'awaiting_approval',attempt:lease,pending_approvals:[{id:'p2'}]}));
  assert.equal(view.writes.length,0);
  assert.equal(sessionRunning(view.snapshot),true);
  assert.equal(view.snapshot.pending_approvals[0].id,'p2');
});

test('a late write response cannot use a snapshot fetched before consuming its terminal', () => {
  let view = beginWrite(initial(),1,'session.prompt');
  view = applySnapshot(view,snapshot({cursor:12}));
  view = consumeEvents(view,[fact(11,{type:'attempt_started',lease}),fact(12,{type:'attempt_finished',lease})]);
  view = finishWrite(view,1,null,snapshot({cursor:12}));
  assert.match(sessionBlocked(view.snapshot,view),/结束结果/);
  view = applySnapshot(view,snapshot({cursor:12}));
  assert.equal(sessionBlocked(view.snapshot,view),'');
});

test('an uncertain fork cannot settle on another execution in its source session', () => {
  let view = beginWrite(initial({binding:{plugin:'strongflow',frozen:true}}),1,'session.fork');
  view = finishWrite(view,1,{code:'transport_unknown',outcome_unknown:true});
  view = consumeEvents(view,[fact(11,{type:'attempt_started',lease}),fact(12,{type:'attempt_finished',lease})]);
  view = applySnapshot(view,snapshot({cursor:12,binding:{plugin:'strongflow',frozen:true}}));
  assert.equal(view.writes.length,1);
  assert.match(sessionBlocked(view.snapshot,view),/还不能确定/);
});

test('an unknown prompt cannot inherit an existing or subsequently observed execution', () => {
  let view = beginWrite(initial({state:'running', attempt:lease}), 1, 'session.prompt');
  view = finishWrite(view, 1, {code:'transport_unknown', outcome_unknown:true});
  view = consumeEvents(view, [fact(11, {type:'attempt_finished', lease})]);
  view = applySnapshot(view, snapshot({cursor:11}));
  assert.equal(view.writes.length, 1);
  view = consumeEvents(view, [fact(12, {type:'attempt_started', lease}), fact(13, {type:'attempt_finished', lease})]);
  view = applySnapshot(view, snapshot({cursor:13}));
  assert.equal(view.writes.length, 1);
});

for (const order of ['receipt-first', 'terminal-first']) {
  test(`a no-op cancel settles only itself with ${order}`, () => {
    let view = beginWrite(initial(), 1, 'session.prompt');
    const completed = snapshot({cursor:12});
    if (order === 'terminal-first') {
      view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
      view = applySnapshot(view, completed);
    }
    view = beginWrite(view, 2, 'session.cancel');
    view = finishWrite(view, 2, null, {cancelled:false});
    assert.equal(view.writes.length, 1, 'no-op cancel has no outstanding effect, original prompt still does');
    view = finishWrite(view, 1, null, completed);
    if (order === 'receipt-first') {
      view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
    }
    view = applySnapshot(view, completed);
    assert.equal(sessionBlocked(view.snapshot, view), '');
  });
}

test('a known unrelated no-op cancel cannot erase an uncorrelated prompt', () => {
  let view = finishWrite(beginWrite(initial(), 1, 'session.prompt'), 1, {code:'transport_unknown', outcome_unknown:true});
  view = finishWrite(beginWrite(view, 2, 'session.cancel'), 2, null, {cancelled:false});
  view = applySnapshot(view, snapshot());
  assert.equal(view.writes.length, 1);
  assert.equal(view.writes[0].key, 1);
  assert.match(sessionBlocked(view.snapshot, view), /还不能确定/);
});

test('a lost cancel receipt remains blocked after the original prompt succeeds', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease})]);
  view = applySnapshot(view, snapshot({cursor:11, state:'running', attempt:lease}));
  view = beginWrite(view, 2, 'session.cancel');
  view = finishWrite(view, 2, {code:'transport_unknown', outcome_unknown:true});
  view = consumeEvents(view, [fact(12, {type:'attempt_finished', lease})]);
  view = finishWrite(view, 1, null, snapshot({cursor:12}));
  view = applySnapshot(view, snapshot({cursor:12}));
  assert.equal(view.writes.length, 1, 'a request whose dispatch is unknown needs its own receipt');
  assert.equal(view.writes[0].key, 2);
});

for (const order of ['receipt-first', 'events-first', 'cancel-receipt-last']) {
  test(`an early true cancel uses its own pending prompt completion with ${order}`, () => {
    let view = beginWrite(initial(), 1, 'session.prompt');
    view = beginWrite(view, 2, 'session.cancel');
    const complete = snapshot({cursor:12});
    if (order !== 'cancel-receipt-last') view = finishWrite(view, 2, null, {cancelled:true});
    if (order === 'receipt-first') view = finishWrite(view, 1, null, complete);
    view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
    view = applySnapshot(view, complete, false, 10);
    if (order !== 'receipt-first') view = finishWrite(view, 1, null, complete);
    assert.match(sessionBlocked(view.snapshot, view), /结束结果/, 'a read started before consuming the terminal is insufficient');
    view = applySnapshot(view, complete);
    if (order === 'cancel-receipt-last') {
      assert.match(sessionBlocked(view.snapshot, view), /结束结果/, 'cancel still needs its own known receipt');
      view = finishWrite(view, 2, null, {cancelled:true});
    }
    assert.equal(sessionBlocked(view.snapshot, view), '');
    assert.equal(view.writes.length, 0);
  });
}

test('an early true cancel cannot use an unrelated or missing prompt terminal', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = finishWrite(beginWrite(view, 2, 'session.cancel'), 2, null, {cancelled:true});
  const unrelated = {...lease, attempt_id:'other-client'};
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease:unrelated}), fact(12, {type:'attempt_finished', lease:unrelated})]);
  view = applySnapshot(view, snapshot({cursor:12}));
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/);
  view = finishWrite(view, 1, null, snapshot({cursor:14}));
  view = consumeEvents(view, [fact(14, {type:'agent', event:{type:'agent_end', messages:[]}})]);
  view = applySnapshot(view, snapshot({cursor:14}));
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/, 'a successful prompt cursor without its exact attempt terminal is insufficient');
});

test('an early cancel keeps both unknown receipt obligations separate', () => {
  for (const unknown of ['session.prompt', 'session.cancel']) {
    let view = beginWrite(initial(), 1, 'session.prompt');
    view = beginWrite(view, 2, 'session.cancel');
    view = finishWrite(view, 2, unknown === 'session.cancel' ? {code:'transport_unknown', outcome_unknown:true} : null, {cancelled:true});
    view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
    view = finishWrite(view, 1, unknown === 'session.prompt' ? {code:'transport_unknown', outcome_unknown:true} : null, snapshot({cursor:12}));
    view = applySnapshot(view, snapshot({cursor:12}));
    assert.match(sessionBlocked(view.snapshot, view), /还不能确定/, `${unknown} still needs its own receipt`);
  }
});

test('an early true cancel does not borrow a different local prompt receipt', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = finishWrite(beginWrite(view, 2, 'session.cancel'), 2, null, {cancelled:true});
  view = finishWrite(view, 1, {code:'busy', outcome_unknown:false});
  view = beginWrite(view, 3, 'session.prompt');
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
  view = finishWrite(view, 3, null, snapshot({cursor:12}));
  view = applySnapshot(view, snapshot({cursor:12}));
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/);
  assert.equal(view.writes.length, 1);
  assert.equal(view.writes[0].key, 2);
});

test('a malformed early cancel receipt cannot borrow a successful prompt completion', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = finishWrite(beginWrite(view, 2, 'session.cancel'), 2, null, {});
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
  view = finishWrite(view, 1, null, snapshot({cursor:12}));
  view = applySnapshot(view, snapshot({cursor:12}));
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/);
});

test('delayed snapshots cannot recreate a completed attempt or freeze interrupted calls', () => {
  const call = id => ({call:{id}, state:'outcome_unknown', result:{outcome_unknown:true}});
  let view = initial({cursor:12, unresolved_calls:[call('c1'), call('c2')]});
  assert.equal(sessionBlocked(view.snapshot, view), '');
  view = applySnapshot(view, snapshot({cursor:12, unresolved_calls:[call('c1'), call('c2')]}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  view = applySnapshot(view, snapshot({cursor:14}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  view = consumeEvents(view, [fact(16, {type:'attempt_started', lease}), fact(17, {type:'attempt_finished', lease})]);
  view = applySnapshot(view, snapshot({cursor:16, state:'running', attempt:lease}));
  view = applySnapshot(view, snapshot({cursor:17}));
  assert.equal(sessionBlocked(view.snapshot, view), '', 'the old running read must not resurrect a consumed terminal');
});

test('a stale same-cursor read cannot revoke snapshot coverage before a late receipt', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease})]);
  view = applySnapshot(view, snapshot({cursor:12}), false, 12);
  view = applySnapshot(view, snapshot({cursor:12}), false, 10);
  view = finishWrite(view, 1, null, snapshot({cursor:12}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
});

test('historical proof waits for a snapshot requested after recovery, even at an unchanged forward cursor', () => {
  let view = beginWrite(initial(), 1, 'session.prompt');
  view = finishWrite(beginWrite(view, 2, 'session.cancel'), 2, null, {cancelled:true});
  const other = {...lease, attempt_id:'other-client', fence:2};
  view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease}), {...fact(13, {type:'attempt_started', lease:other}), attempt:other}, {...fact(14, {type:'attempt_finished', lease:other}), attempt:other}]);
  view = applySnapshot(view, snapshot({cursor:14}));
  view = finishWrite(view, 1, null, snapshot({cursor:12}));
  assert.equal(terminalReadCursor(view), 12);
  const requestedEpoch = view.proofEpoch;
  view = consumeTerminalRead(view, 12, [fact(12, {type:'attempt_finished', lease})]);
  assert.equal(terminalReadCursor(view), null);
  assert.equal(view.cursor, 14, 'historical evidence must not rewind or advance the forward cursor');
  view = applySnapshot(view, snapshot({cursor:14}), false, 14, requestedEpoch);
  assert.match(sessionBlocked(view.snapshot, view), /结束结果/, 'an in-flight read cannot cover newly recovered evidence');
  view = applySnapshot(view, snapshot({cursor:14}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  assert.equal(view.writes.length, 0);
  view = beginWrite(view, 3, 'session.prompt');
  view = consumeTerminalRead(view, 12, [fact(12, {type:'attempt_finished', lease})]);
  view = finishWrite(view, 1, null, snapshot({cursor:12}));
  view = finishWrite(view, 2, null, {cancelled:true});
  assert.equal(view.writes.length, 1, 'late duplicate receipts/proofs cannot release a later write');
  assert.equal(view.writes[0].key, 3);
});

test('unknown prompt and cancel receipts do not schedule historical guesses', () => {
  for (const unknown of [1, 2]) {
    let view = beginWrite(initial(), 1, 'session.prompt');
    view = beginWrite(view, 2, 'session.cancel');
    const other = {...lease, attempt_id:'other-client', fence:2};
    view = consumeEvents(view, [fact(11, {type:'attempt_started', lease}), fact(12, {type:'attempt_finished', lease}), {...fact(13, {type:'attempt_started', lease:other}), attempt:other}, {...fact(14, {type:'attempt_finished', lease:other}), attempt:other}]);
    view = finishWrite(view, 1, unknown === 1 ? {code:'transport_unknown', outcome_unknown:true} : null, snapshot({cursor:12}));
    view = finishWrite(view, 2, unknown === 2 ? {code:'transport_unknown', outcome_unknown:true} : null, {cancelled:true});
    assert.equal(terminalReadCursor(view), null);
    view = applySnapshot(view, snapshot({cursor:14}));
    assert.match(sessionBlocked(view.snapshot, view), /还不能确定/);
  }
});

test('a legacy reconciliation rejection no longer locks the session', () => {
  let view = finishWrite(beginWrite(initial(), 1, 'session.prompt'), 1, {code:'needs_reconciliation', outcome_unknown:false});
  view = consumeEvents(view, [fact(11, {type:'reconciled', reconciliation:{call_id:'not-this-call'}})]);
  view = applySnapshot(view, snapshot({cursor:11}));
  assert.equal(sessionBlocked(view.snapshot, view), '');
  assert.equal(stateLabel(view.snapshot, view), '就绪');
});


test('long text and full tool records retain the final bytes', () => {
  const text = 'x'.repeat(70000) + 'TAIL';
  assert.equal(messageText({role:'assistant',content:[{type:'text',text}]}), text);
  const presentation = messagePresentation({role:'toolResult',tool_name:'execute_code',content:[{type:'text',text}],structured_content:{status:'completed',outputs:[]}});
  assert.equal(presentation.raw, text);
});

test('usage and tool deltas keep text and unconfirmed raw arguments', () => {
  const record = (cursor, event) => ({cursor,event:{type:'message_update',event}});
  let view = consumeEvents(createView('s1'), [record(1,{type:'tool_call_start',index:1,partial:{content:[{type:'text',text:'kept'},{type:'toolCall',id:'c',name:'tool',arguments:{}}]}})]);
  view = consumeEvents(view, [record(2,{type:'tool_call_delta',index:1,delta:'{"x":'}),record(3,{type:'tool_call_delta',index:1,delta:'1}'}),record(4,{type:'usage_update',usage:{},usage_status:'reported',usage_fields:{},response_id:null,response_model:null})]);
  assert.equal(view.liveText,'kept');
  assert.equal(view.liveMessage.content[1].arguments,'{"x":1}');
  assert.equal(view.liveMessage.content[1].arguments_error,'tool argument stream is incomplete');
});

test('opening an active stream resumes text, thinking, tool arguments and usage at the snapshot cursor', () => {
  const open = {role:'assistant',content:[
    {type:'text',text:'Hello'},
    {type:'thinking',thinking:'Consider'},
    {type:'toolCall',id:'call-1',name:'execute_code',arguments:'{"code":'},
  ]};
  let view = initial({state:'running',open_message:open,messages:[{role:'assistant',content:[{type:'text',text:'Earlier answer'}]}]});
  assert.equal(view.liveText,'Hello');
  const update = (cursor,event) => ({cursor,event:{type:'message_update',event}});
  view = consumeEvents(view,[
    update(11,{type:'text_delta',index:0,delta:' world'}),
    update(12,{type:'thinking_delta',index:1,delta:' this'}),
    update(13,{type:'tool_call_delta',index:2,delta:'"return 1"}'}),
    update(14,{type:'usage_update',usage:{input:7},usage_status:'reported',usage_fields:{input:true},response_id:'r',response_model:'m'}),
  ]);
  assert.equal(view.cursor,14);
  assert.equal(view.liveText,'Hello world');
  assert.equal(view.liveMessage.content[1].thinking,'Consider this');
  assert.equal(view.liveMessage.content[2].arguments,'{"code":"return 1"}');
  assert.deepEqual(view.liveMessage.usage,{input:7});
  assert.equal(messageText(view.snapshot.messages[0]),'Earlier answer');
  assert.equal(open.content[0].text,'Hello');
  view = consumeEvents(view,[{cursor:15,event:{type:'message_end',message:view.liveMessage}}]);
  assert.equal(view.liveMessage,null);
  assert.equal(view.liveText,'');
});

test('a snapshot ahead of consumed events never reinitializes the active stream', () => {
  let view = initial({state:'running',open_message:{role:'assistant',content:[{type:'text',text:'A'}]}});
  view = applySnapshot(view,snapshot({cursor:12,state:'running',open_message:{role:'assistant',content:[{type:'text',text:'ABC'}]}}));
  assert.equal(view.cursor,10);
  assert.equal(view.liveText,'A');
  view = consumeEvents(view,[{cursor:11,event:{type:'message_update',event:{type:'text_delta',index:0,delta:'B'}}},{cursor:12,event:{type:'message_update',event:{type:'text_delta',index:0,delta:'C'}}}]);
  assert.equal(view.liveText,'ABC');
});

test('committed history is never used as an active stream checkpoint', () => {
  const view = initial({messages:[{role:'assistant',content:[{type:'text',text:'Done'}]}]});
  assert.equal(view.liveMessage,null);
  assert.equal(view.liveText,'');
});

test('late cell terminal updates the card and survives reconnect without rewriting the receipt', () => {
  const message = {role:'toolResult', tool_name:'execute_code', tool_call_id:'call', content:[], is_error:false, structured_content:{cell_id:'cell',status:'running',vm_alive:true,outputs:[]}};
  const original = JSON.stringify(message);
  let view = initial({messages:[message], executions:[{execution_id:'cell',state:'running',terminal:null}]});
  const execution = {execution_id:'cell',state:'failed',terminal:{type:'failed',error:'actual host failure'}};
  view = consumeEvents(view,[{session_id:'s1',cursor:11,event:{type:'execution_finished',execution}}]);
  assert.equal(messagePresentation(message,view.executions.cell).status,'failed');
  assert.equal(messagePresentation(message,view.executions.cell).text,'actual host failure');
  const reconnected = initial({cursor:11,messages:[message],executions:[execution]});
  assert.equal(messagePresentation(message,reconnected.executions.cell).status,'failed');
  assert.equal(JSON.stringify(message),original);
  assert.equal(messagePresentation(message,{...execution,execution_id:'other'}).status,'running');
});
