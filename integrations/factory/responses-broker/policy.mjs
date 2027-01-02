import { constants } from 'node:fs';
import { open, realpath } from 'node:fs/promises';
import { isAbsolute } from 'node:path';

export const resource = 'https://api.openai.com/v1';
export const issuer = 'https://auth.openai.com';
export const clientID = value => typeof value === 'string' && /^oaiapp_[A-Za-z0-9_-]{1,128}$/.test(value);
export const planGrant = scopes => Array.isArray(scopes) && scopes.includes('chatgpt.tokens.use.direct') && scopes.includes('resource.invoke');
export const object = x => x !== null && typeof x === 'object' && !Array.isArray(x);
export const keys = (x, allowed) => object(x) && Object.keys(x).every(k => allowed.includes(k));
const text = x => typeof x === 'string';
const optional = (x, valid) => x === undefined || valid(x);
const list = (x, valid, max) => Array.isArray(x) && x.length <= max && x.every(valid);
const name = x => text(x) && /^[A-Za-z0-9_-]{1,128}$/.test(x);

function inputItem(x) {
  if (!object(x)) return false;
  if (x.type === undefined || x.type === 'message') {
    return keys(x, ['type', 'role', 'content', 'id', 'status', 'phase']) && ['developer', 'user', 'assistant'].includes(x.role) &&
      (text(x.content) || list(x.content, c => {
        if (c?.type === 'input_text' || c?.type === 'output_text') {
          return keys(c, ['type', 'text', 'annotations']) && text(c.text) &&
            optional(c.annotations, a => Array.isArray(a) && !a.length);
        }
        return c?.type === 'refusal' && keys(c, ['type', 'refusal']) && text(c.refusal);
      }, 128));
  }
  if (x.type === 'reasoning') {
    return keys(x, ['type', 'id', 'summary', 'encrypted_content', 'status']) && optional(x.id, text) &&
      optional(x.encrypted_content, y => y === null || text(y)) && list(x.summary,
        s => keys(s, ['type', 'text']) && s.type === 'summary_text' && text(s.text), 32);
  }
  const base = ['type', 'id', 'call_id', 'status'];
  if (!text(x.call_id)) return false;
  if (x.type === 'function_call') return keys(x, [...base, 'name', 'namespace', 'arguments']) && name(x.name) && text(x.arguments) && optional(x.namespace, name);
  if (x.type === 'custom_tool_call') return keys(x, [...base, 'name', 'namespace', 'input']) && name(x.name) && text(x.input) && optional(x.namespace, name);
  return ['function_call_output', 'custom_tool_call_output'].includes(x.type) && keys(x, [...base, 'output']) &&
    (text(x.output) || list(x.output, o => keys(o, ['type', 'text']) && o.type === 'input_text' && text(o.text), 128));
}

function localTool(t) {
  if (!object(t) || !name(t.name) || !optional(t.description, text)) return false;
  const base = ['type', 'name', 'description'];
  if (t.type === 'function') return keys(t, [...base, 'strict', 'parameters']) && optional(t.strict, x => typeof x === 'boolean') && optional(t.parameters, object);
  if (t.type !== 'custom' || !keys(t, [...base, 'format'])) return false;
  const f = t.format;
  return f === undefined || (f?.type === 'text' && keys(f, ['type'])) ||
    (f?.type === 'grammar' && keys(f, ['type', 'syntax', 'definition']) && ['lark', 'regex'].includes(f.syntax) && text(f.definition));
}

function tool(t) {
  if (t?.type !== 'namespace') return localTool(t);
  return keys(t, ['type', 'name', 'description', 'tools']) && name(t.name) && optional(t.description, text) && list(t.tools, localTool, 64);
}

export function responseBody(x, model) {
  if (!keys(x, ['model', 'input', 'instructions', 'store', 'stream', 'tools', 'tool_choice', 'parallel_tool_calls', 'include', 'reasoning', 'prompt_cache_key']) ||
      x.model !== model || !list(x.input, inputItem, 512) || !x.input.length ||
      !optional(x.store, v => v === false) || !optional(x.stream, v => v === true) ||
      !optional(x.instructions, text) || !optional(x.prompt_cache_key, v => text(v) && v.length <= 64) ||
      !optional(x.tools, v => list(v, tool, 64)) || !optional(x.tool_choice, v => ['auto', 'none', 'required'].includes(v)) ||
      !optional(x.parallel_tool_calls, v => typeof v === 'boolean') ||
      !optional(x.include, v => list(v, y => y === 'reasoning.encrypted_content', 1)) ||
      !optional(x.reasoning, r => keys(r, ['effort', 'summary']) &&
        optional(r.effort, v => ['none', 'minimal', 'low', 'medium', 'high', 'xhigh'].includes(v)) &&
        optional(r.summary, v => ['auto', 'concise', 'detailed'].includes(v)))) return null;
  return JSON.stringify({ ...x, store: false, stream: true });
}

export async function privateJSON(path, owner = process.getuid()) {
  if (!isAbsolute(path) || path !== await realpath(path)) throw new Error('private file path');
  const fd = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const st = await fd.stat();
    if (!st.isFile() || st.uid !== owner || st.nlink !== 1 || (st.mode & 0o777) !== 0o600 || st.size > 32_768) throw new Error('private file mode');
    const buf = Buffer.alloc(32_769);
    const { bytesRead } = await fd.read(buf);
    if (bytesRead !== st.size) throw new Error('private file changed');
    return JSON.parse(buf.subarray(0, bytesRead));
  } finally { await fd.close(); }
}

// The protected file is an operator-approved handoff from the separate verified OAuth flow.
// Claims here are consistency/expiry checks, not signature verification or proof of eligibility.
export function leaseToken(record, client, subject, now = Math.floor(Date.now() / 1000)) {
  if (!keys(record, ['client_id', 'subject', 'scopes', 'access_token', 'expires_at']) || !clientID(client) ||
      !text(subject) || !subject || record.client_id !== client || record.subject !== subject || !planGrant(record.scopes) ||
      !Number.isSafeInteger(record.expires_at) || record.expires_at <= now || record.expires_at > now + 3600 ||
      !text(record.access_token) || record.access_token.length > 16_384 ||
      !/^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(record.access_token)) throw new Error('invalid OAuth handoff');
  const claims = JSON.parse(Buffer.from(record.access_token.split('.')[1], 'base64url'));
  if (!object(claims) || claims.iss !== issuer || claims.aud !== resource || claims.client_id !== client || claims.sub !== subject ||
      !text(claims.scope) || !planGrant(claims.scope.split(/\s+/)) || !Number.isSafeInteger(claims.exp) || claims.exp < record.expires_at ||
      !Number.isSafeInteger(claims.nbf) || claims.nbf > now) throw new Error('OAuth claims mismatch');
  return record.access_token;
}
