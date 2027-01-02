import { definitions, instructions, loop, need, object } from './tools.mjs';

// This adapter's schemas are flat string-only objects. Count decoded keys
// so duplicate arguments (including escaped aliases) cannot become last-wins.
const token = String.raw`"(?:[^"\\\x00-\x1f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"`;
const pair = `${token}\\s*:\\s*${token}`;
const flat = new RegExp(`^\\s*\\{\\s*(?:${pair}(?:\\s*,\\s*${pair})*)?\\s*\\}\\s*$`);
const key = new RegExp(`(${token})\\s*:\\s*${token}`, 'g');
function argumentsObject(raw) {
  need(typeof raw === 'string' && flat.test(raw));
  const keys = Array.from(raw.matchAll(key), m => JSON.parse(m[1]));
  need(new Set(keys).size === keys.length);
  try { return JSON.parse(raw); } catch { need(false); }
}

function completed(raw) {
  need(typeof raw === 'string' && /\r?\n\r?\n$/.test(raw));
  let result;
  for (const frame of raw.split(/\r?\n\r?\n/)) {
    if (!frame) continue;
    const lines = frame.split(/\r?\n/);
    const parts = lines.filter(x => x.startsWith('data:')).map(x => x.slice(5).replace(/^ /, ''));
    if (!parts.length) { need(lines.every(x => x.startsWith(':'))); continue; }
    need(!result);
    let e;
    try { e = JSON.parse(parts.join('\n')); } catch { need(false); }
    const events = lines.filter(x => x.startsWith('event:'));
    need(object(e) && typeof e.type === 'string' && events.length <= 1 &&
      (!events.length || events[0].slice(6).trim() === e.type));
    need(!['response.failed', 'response.incomplete', 'error'].includes(e.type));
    if (e.type === 'response.completed') { need(object(e.response)); result = e.response; }
  }
  need(result);
  return result;
}

const wire = {
  route: '/v1/responses',
  start: prompt => [{ type: 'message', role: 'user', content: prompt }],
  request: (model, input) => ({ model, instructions, input, store: false, stream: true,
    tools: definitions.map(({ name, description, schema }) => ({ type: 'function', name, description, parameters: schema, strict: true })),
    tool_choice: 'auto', parallel_tool_calls: false, include: ['reasoning.encrypted_content'] }),
  parse(data, model) {
    const r = completed(data);
    need(r.model === model && r.status === 'completed' && !r.error && !r.incomplete_details &&
      Array.isArray(r.output) && r.output.length > 0 && r.output.length <= 16);
    const items = r.output.map(o => {
      need(object(o));
      if (o.type === 'reasoning') {
        need(typeof o.encrypted_content === 'string' && o.encrypted_content.length > 0 && Array.isArray(o.summary));
        return { type: o.type, id: o.id, encrypted_content: o.encrypted_content, summary: o.summary };
      }
      if (o.type === 'message') {
        need(o.role === 'assistant' && o.status === 'completed' && Array.isArray(o.content) && o.content.length > 0 &&
          o.content.every(c => c?.type === 'output_text' && typeof c.text === 'string' && Array.isArray(c.annotations) && !c.annotations.length));
        return { type: o.type, id: o.id, role: o.role, content: o.content.map(c => ({ type: c.type, text: c.text, annotations: [] })), status: o.status };
      }
      need(o.type === 'function_call' && o.status === 'completed' && !o.namespace);
      return { type: o.type, id: o.id, call_id: o.call_id, name: o.name, arguments: o.arguments, status: o.status };
    });
    const tools = items.filter(x => x.type === 'function_call');
    if (!tools.length) { need(items.some(o => o.type === 'message')); return { items }; }
    need(tools.length === 1);
    return { items, call: { id: tools[0].call_id, name: tools[0].name, args: argumentsObject(tools[0].arguments) } };
  },
  append(history, items, call_id, output) {
    history.push(...items, { type: 'function_call_output', call_id, output });
  },
};

// Codex model over SIWC Responses. Not the native codex-v1 CLI path.
export const edit = (job, unixTransport) => loop(job, unixTransport, wire);
