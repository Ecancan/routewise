import assert from 'node:assert/strict';
import { test } from 'node:test';

const model = 'fixture-model';
const api = [
  ['claude', '/v1/messages', (m, name, input) => ({ model: m, type: 'message', role: 'assistant',
    stop_reason: name ? 'tool_use' : 'end_turn', content: name ? [{ type: 'tool_use', id: 'toolu_1', name, input }] : [{ type: 'text', text: 'Done' }] })],
  ['codex', '/v1/responses', (m, name, input) => `event: response.completed\ndata: ${JSON.stringify({ type: 'response.completed', response: {
    model: m, status: 'completed', output: name ? [{ type: 'function_call', call_id: 'call_1', name, arguments: JSON.stringify(input), status: 'completed' }] : [{ type: 'message', role: 'assistant', content: [{type: 'output_text', text: 'Done', annotations: []}], status: 'completed' }],
  } })}\n\n`],
];
for (const [id, path, reply] of api) {
  const module = () => import(`./${id}.mjs`);
  const run = (edit, transport, invoke, signal = new AbortController().signal) => edit({ model, task: 'Edit a greeting', observation: '', signal, invoke }, transport);
  test(`${id}: edit uses only the fixed route, and feeds back the linked tool result`, async () => {
    const { edit } = await module();
    let n = 0;
    await run(edit, async (route, body) => {
      assert.equal(route, path);
      assert.equal(body.model, model);
      assert.deepEqual(body.tools.map(x => x.name), ['list', 'read', 'replace']);
      if (id === 'codex') {
        assert.equal(body.store, false);
        assert.equal(body.stream, true);
        assert.equal(body.parallel_tool_calls, false);
        for (const k of ['previous_response_id', 'max_output_tokens']) assert.equal(k in body, false);
        if (n) assert.equal(body.input.at(-1).call_id, 'call_1');
      } else {
        assert.equal(body.tool_choice.disable_parallel_tool_use, true);
        if (n) assert.equal(body.messages.at(-1).content[0].tool_use_id, 'toolu_1');
      }
      if (n++) assert.ok(JSON.stringify(body).includes('b'.repeat(64)));
      return reply(model, n === 1 ? 'replace' : null, { path: 'message.txt', expect_sha256: 'a'.repeat(64), text: 'Hello' });
    }, async (op, args) => {
      assert.equal(op, 'replace');
      assert.equal(args.text, 'Hello');
      return { ok: true, result: { sha256: 'b'.repeat(64) } };
    });
    assert.equal(n, 2);
  });
  test(`${id}: rejects unknown tools, malformed inputs and wrong model without acting`, async () => {
    const { edit } = await module();
    for (const [m, name, args] of [[model, 'shell', {}], [model, 'read', { path: 'message.txt', cwd: '/tmp' }], ['other-model', 'list', {}]]) {
      let invoked = false;
      await assert.rejects(run(edit, async () => reply(m, name, args), () => { invoked = true; }), /editor response rejected/);
      assert.equal(invoked, false);
    }
  });
  test(`${id}: broker failure and abort never retry or execute a tool`, async () => {
    const { edit } = await module();
    let n = 0;
    for (const code of [401, 403, 429]) {
      await assert.rejects(run(edit, async () => { n++; throw new Error(`broker HTTP ${code}`); }, assert.fail), /broker HTTP/);
    }
    const c = new AbortController();
    await assert.rejects(run(edit, async () => { n++; c.abort(); return reply(model, 'list', {}); }, assert.fail, c.signal), { name: 'AbortError' });
    assert.equal(n, 4);
  });
  test(`${id}: explicit completion without successful replacement is not success`, async () => {
    const { edit } = await module();
    await assert.rejects(run(edit, async () => reply(model), assert.fail), /editor response rejected/);
  });
}

test('codex: incomplete, inconsistent and repeated terminal SSE reject before any action', async () => {
  const { edit } = await import('./codex.mjs');
  const [, , reply] = api[1];
  const valid = reply(model, 'list', {});
  for (const body of [valid.trimEnd(), valid.replace('event: response.completed', 'event: error'), valid + valid,
    valid.replace('"arguments":"{}"', '"arguments":"{\\"x\\":1,\\"x\\":2}"'),
    `event: response.incomplete\ndata: {"type":"response.incomplete"}\n\n${valid}`]) {
    await assert.rejects(edit({ model, task: 'Edit', invoke: assert.fail, signal: new AbortController().signal }, async () => body), /editor response rejected/);
  }
});
