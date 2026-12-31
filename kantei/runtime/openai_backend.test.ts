import { expect, spyOn, test } from 'bun:test';
import { runOpenAIBackend } from './openai_backend.ts';
import type { OpenAIProviderConfig } from './provider.ts';

const config: OpenAIProviderConfig = {
  api_key: 'test', auth_account_id: 'fixture', base_url: 'https://chatgpt.com/test',
  model: 'fixture', service_tier: 'default', thinking_effort: 'medium', timeout_ms: 3000,
};

const schema = {
  type: 'object', additionalProperties: false,
  properties: { decision: { type: 'string' }, rejection_reason: { type: 'string' } },
  required: ['decision', 'rejection_reason'],
};

test('a streaming critic shares its routing hint before the first turn finishes', async () => {
  const stream = new TransformStream<Uint8Array>();
  const writer = stream.writable.getWriter();
  const send = (event: object) =>
    writer.write(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`));
  const fetch = spyOn(globalThis, 'fetch').mockResolvedValue(new Response(stream.readable, {
    headers: { 'Content-Type': 'text/event-stream', 'x-codex-turn-state': 'route' },
  }));
  const events: unknown[] = [];
  const ready = Promise.withResolvers<void>();
  try {
    const run = runOpenAIBackend({
      config, response_schema: schema, instructions: 'Review', user_input: 'input', tools: [],
      exec_description: 'Read evidence', cache_key: 'fixture', max_steps: 1, final_prompt: '',
    }, config, {
      emit: event => { events.push(event); ready.resolve(); },
      rpc: async () => { throw new Error('unexpected RPC'); },
      sanitize: String, signal: AbortSignal.timeout(3000),
    });
    const item = { type: 'message', role: 'assistant', id: 'msg', content: [] };
    await send({ type: 'response.created', response: { id: 'one' } });
    await send({ type: 'response.output_item.added', output_index: 0, item });
    await ready.promise;
    expect(events).toEqual([{ type: 'prefix_ready', turn_state: 'route' }]);

    await send({ type: 'response.completed', response: {
      id: 'one', status: 'completed', usage: { input_tokens: 10, output_tokens: 1 },
      output: [{ ...item, status: 'completed', content: [{ type: 'output_text', text: 'ok', annotations: [] }] }],
    } });
    await writer.close();
    expect((await run).text).toBe('ok');
    expect(events).toHaveLength(2);
    expect(events[1]).toMatchObject({ type: 'usage' });
  } finally {
    fetch.mockRestore();
  }
});

for (const mode of ['headroom', 'repeat-headroom', 'overflow', 'repeat', 'unrelated']) {
  test('context reset preserves evidence and budgets: ' + mode, async () => {
    const fetch = spyOn(globalThis, 'fetch').mockRejectedValue(new Error('unexpected request'));
    const messages: unknown[] = [];
    const reply = (item: object, tokens = 20) => {
      const response = { id: 'response', status: 'completed', output: [{ ...item, status: 'completed' }],
        usage: { input_tokens: tokens, output_tokens: 10 } };
      fetch.mockResolvedValueOnce(new Response('data: ' + JSON.stringify({ type: 'response.completed', response }) + '\n\n', {
        headers: { 'Content-Type': 'text/event-stream' },
      }));
    };
    const reject = () => {
      const code = mode === 'unrelated' ? 'invalid_request_error' : 'context_length_exceeded';
      fetch.mockResolvedValueOnce(Response.json({ error: { message: 'too large', code } }, { status: 400 }));
    };
    const lookup = {
      type: 'function_call', name: 'exec', id: 'fc', call_id: 'call',
      arguments: JSON.stringify({ code: '// Check: Is the call guarded?\ntext(await tools.read_file({path:"one.rs"}))' }),
    };
    const proactive = mode.endsWith('headroom');
    // With 10 output tokens, this reaches the 252K window's answer reserve.
    // At 115K only an explicit provider overflow should cause a reset.
    reply(lookup, proactive ? 235_606 : 115_000);
    if (!proactive) reject();
    if (mode === 'repeat-headroom') reply(lookup, 235_606);
    if (mode === 'repeat') reject();
    if (mode === 'headroom') reply(lookup);
    reply({ type: 'message', id: 'msg', role: 'assistant',
      content: [{ type: 'output_text', text: 'final', annotations: [] }] });
    try {
      const run = runOpenAIBackend({
        config, response_schema: schema, instructions: 'Review', tools: [{ name: 'read_file' }],
        user_input: 'pinned diff', stage_input: 'Candidate #1', role_instructions: 'Falsify',
        exec_description: 'Read evidence', cache_key: 'fixture',
        max_steps: mode === 'repeat-headroom' ? 3 : 2, final_prompt: 'Final JSON',
      }, config, {
        emit: event => messages.push(event), rpc: async () => 'verified caller',
        sanitize: String, signal: AbortSignal.timeout(3000),
      });
      if (mode === 'repeat-headroom') {
        await expect(run).rejects.toThrow();
        expect(messages.filter(e => (e as { type: string }).type === 'context_recovery')).toEqual([
          { type: 'context_recovery', reason: 'headroom', remaining: 2 },
        ]);
        expect(fetch).toHaveBeenCalledTimes(2);
        return;
      }
      if (mode === 'repeat' || mode === 'unrelated') {
        await expect(run).rejects.toThrow();
        expect(fetch).toHaveBeenCalledTimes(mode === 'repeat' ? 3 : 2);
        return;
      }
      expect(await run).toMatchObject({ text: 'final', steps: 3, tool_calls: mode === 'headroom' ? 2 : 1 });
      const bodies = await Promise.all(fetch.mock.calls.map(call => new Request(...call).json()));
      expect(bodies).toHaveLength(3);
      const reset = bodies[mode === 'headroom' ? 1 : 2];
      expect(reset.input.slice(0, 3)).toEqual(bodies[0].input);
      expect(reset.tools).toEqual(bodies[0].tools);
      expect(reset.text).toEqual(bodies[0].text);
      expect(reset.input[3].role).toBe('user');
      expect(reset.input[3].content).toContain('verified caller');
      expect(reset.input[3].content).toContain('Is the call guarded?');
      expect(bodies[2].tool_choice).toBe('none');
      expect(messages).toContainEqual({ type: 'context_recovery', reason: mode, remaining: mode === 'headroom' ? 1 : 0 });
    } finally {
      fetch.mockRestore();
    }
  });
}

for (const extraLookup of [false, true]) {
  test(extraLookup
    ? 'a lookup beyond the evidence budget is denied and marks the stage exhausted'
    : 'the last allowed lookup can inform a completed falsifier decision', async () => {
    const decision = '{"decision":"rejected","rejection_reason":"unreachable"}';
    const fetch = spyOn(globalThis, 'fetch').mockRejectedValue(new Error('unexpected turn'));
    const answerTurn = extraLookup ? 4 : 3;
    for (let turn = 1; turn <= answerTurn; turn++) {
      const item = turn < answerTurn ? {
        type: 'function_call', id: 'fc' + turn, call_id: 'call' + turn, name: 'exec',
        arguments: JSON.stringify({ code: 'text(await tools.read_file({path: "one.rs"}))' }),
      } : {
        type: 'message', id: 'msg', role: 'assistant',
        content: [{ type: 'output_text', text: decision, annotations: [] }],
      };
      const response = { id: 'resp' + turn, status: 'completed', output: [{ ...item, status: 'completed' }] };
      fetch.mockResolvedValueOnce(new Response('data: ' + JSON.stringify({ type: 'response.completed', response }) + '\n\n', {
        headers: { 'Content-Type': 'text/event-stream' },
      }));
    }
    const lookups: unknown[] = [];
    try {
      const result = await runOpenAIBackend({
        config, response_schema: schema, instructions: 'Review', tools: [{ name: 'read_file' }],
        user_input: 'pinned evidence', stage_input: 'Candidate #0', role_instructions: 'Falsify',
        exec_description: 'Read evidence', cache_key: 'fixture', max_steps: 2, final_prompt: 'Return final JSON now',
      }, config, {
        emit: () => {},
        rpc: async (type, value) => { lookups.push(value?.step); return 'guarded caller'; },
        sanitize: String, signal: AbortSignal.timeout(3000),
      });
      expect(lookups).toEqual([1, 2]);
      expect(result).toMatchObject({
        text: decision, tool_calls: 2, steps: answerTurn, budget_exhausted: extraLookup,
      });
      const bodies = await Promise.all(fetch.mock.calls.map(call => new Request(...call).json()));
      const first = bodies[0];
      expect(first.input).toEqual([
        { role: 'user', content: 'pinned evidence' },
        { role: 'user', content: 'Candidate #0' },
        { role: 'developer', type: 'message', content: 'Falsify' },
      ]);
      let previous = first.input;
      for (const body of bodies) {
        expect(body.instructions).toBe('Review');
        expect(body.text?.format).toMatchObject({ type: 'json_schema', schema, strict: true });
        expect(body.prompt_cache_key).toBe('fixture');
        expect(JSON.stringify(body.tools)).toBe(JSON.stringify(first.tools));
        expect(JSON.stringify(body.input.slice(0, previous.length))).toBe(JSON.stringify(previous));
        previous = body.input;
        expect(body.input.filter((item: { content?: string }) => item.content === 'Falsify')).toHaveLength(1);
      }
      expect(JSON.stringify(bodies[1].input)).toContain('guarded caller');
      expect(bodies[2].tool_choice).toBe('none');
      expect(bodies[2].input.at(-1)).toMatchObject({ role: 'developer', content: 'Return final JSON now' });
      if (extraLookup) {
        expect(bodies[3]).toMatchObject({ tool_choice: 'none' });
      }
    } finally {
      fetch.mockRestore();
    }
  });
}
