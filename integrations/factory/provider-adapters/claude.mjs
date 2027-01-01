import { definitions, instructions, loop, need, object } from './tools.mjs';

const wire = {
  route: '/v1/messages',
  start: prompt => [{ role: 'user', content: prompt }],
  request: (model, messages) => ({ model, system: instructions, messages, max_tokens: 4096,
    tools: definitions.map(({ name, description, schema }) => ({ name, description, input_schema: schema })),
    tool_choice: { type: 'auto', disable_parallel_tool_use: true } }),
  parse(data, model) {
    need(object(data) && data.type === 'message' && data.role === 'assistant' && data.model === model &&
      Array.isArray(data.content) && data.content.length > 0 && data.content.length <= 16);
    const items = data.content.map(b => {
      if (b?.type === 'text' && typeof b.text === 'string') return { type: 'text', text: b.text };
      need(b?.type === 'tool_use' && object(b.input));
      return { type: 'tool_use', id: b.id, name: b.name, input: b.input };
    });
    const tools = items.filter(b => b.type === 'tool_use');
    if (!tools.length) { need(data.stop_reason === 'end_turn'); return { items }; }
    need(tools.length === 1 && data.stop_reason === 'tool_use');
    const { id, name, input: args } = tools[0];
    return { items, call: { id, name, args } };
  },
  append(history, content, id, output, failed) {
    history.push({ role: 'assistant', content }, { role: 'user', content: [
      { type: 'tool_result', tool_use_id: id, content: output, is_error: failed },
    ] });
  },
};

// Messages wire only. Never accepts an Anthropic credential or calls its API directly.
export const edit = (job, unixTransport) => loop(job, unixTransport, wire);
