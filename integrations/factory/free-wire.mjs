import { TextDecoder } from 'node:util';

export const MODEL = 'recursive/flint-v1.1:free';
export const ROUTE = 'factory-free-pilot-v1';
export const SOCKET = '/run/factory-free.sock';
export const TURNS = 8;
export const FRAME = 2 * 1024 * 1024;
export const TOTAL = 8 * 1024 * 1024;
export const FILE = 256 * 1024;
export const SHA = /^[a-f0-9]{64}$/;
export const ERRORS = new Set(['invalid_request','ineligible_endpoint','upstream_denied','rate_limited','upstream_unavailable','wrong_identity','nonzero_or_unknown_cost','invalid_completion','budget']);
export class Fault extends Error {}
export function need(ok, error = 'invalid_request') { if (!ok) throw new Fault(error); }
export function object(o) { return !!o && typeof o === 'object' && !Array.isArray(o); }
export function shape(o, ...keys) { return object(o) && Object.keys(o).length === keys.length && keys.every(k => Object.hasOwn(o,k)); }
export function text(s, max = FILE) {
  return typeof s === 'string' && s.isWellFormed() && !s.includes('\0') && Buffer.byteLength(s) <= max;
}
export function pathName(s) {
  return text(s,512) && s.split('/').every(p => /^[a-zA-Z0-9_@+ -][a-zA-Z0-9_.@+ -]{0,159}$/.test(p) && !/^(AGENTS\.md|SKILL\.md|CODEOWNERS)$/i.test(p) && p.trim() === p);
}
export function json(s) {
  const parsed = JSON.parse(s);
  // JSON.parse alone silently overwrites duplicate keys (including escaped aliases).
  const tokens = s.matchAll(/"(?:[^"\\]|\\.)*"\s*:?|[{}\[\]]/gs);
  const scopes = [];
  for (const [tok] of tokens) {
    if (tok === '{' || tok === '[') { need(scopes.length < 32); scopes.push(tok === '{' ? new Set() : null); }
    else if (tok === '}' || tok === ']') scopes.pop();
    else if (tok.endsWith(':')) {
      const k = JSON.parse(tok.slice(0,-1)); const scope = scopes.at(-1);
      need(scope && !scope.has(k)); scope.add(k);
    }
  }
  need(object(parsed)); return parsed;
}
export function utf8(buf) { return new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(buf); }

export function reader(stream, limit = FRAME) {
  const it = stream[Symbol.asyncIterator](); let total = 0;
  return async () => {
    const chunks = []; let size = 0;
    for (;;) {
      const {done,value} = await it.next();
      if (done) { need(!size); return null; }
      total += value.length; size += value.length;
      need(size <= limit && total <= TOTAL,'budget');
      const end = value.indexOf(10);
      if (end !== -1) {
        need(end === value.length-1);
        chunks.push(value.subarray(0,end));
        const s = utf8(Buffer.concat(chunks)); need(s.length > 0 && !s.includes('\r'));
        return json(s);
      }
      chunks.push(value);
    }
  };
}
export function writer(stream) {
  let total = 0;
  return async (obj) => {
    const frame = Buffer.from(JSON.stringify(obj)+'\n'); total += frame.length;
    need(frame.length <= FRAME && total <= TOTAL,'budget');
    await new Promise((resolve, reject) => stream.write(frame, error => error ? reject(error) : resolve()));
  };
}
export function validArgs(op,a) {
  if (op === 'list' || op === 'preflight') return shape(a);
  if (op === 'read') return shape(a,'path') && text(a.path,512);
  return op === 'replace' && shape(a,'path','expect_sha256','text') && text(a.path,512) &&
    typeof a.expect_sha256 === 'string' && SHA.test(a.expect_sha256) && text(a.text);
}
export function validResult(op,r) {
  if (shape(r,'ok','error') && r.ok === false) return r.error === 'denied' ||
    (op === 'replace' && r.error === 'stale') || (op === 'preflight' && r.error === 'disabled');
  if (!shape(r,'ok','result') || r.ok !== true) return false;
  const a = r.result;
  if (op === 'list') return shape(a,'paths') && Array.isArray(a.paths) && a.paths.length <= 128 &&
    a.paths.every((p,i) => pathName(p) && (!i || p > a.paths[i-1]));
  if (op === 'preflight') return shape(a,'passed') && typeof a.passed === 'boolean';
  const read = op === 'read';
  return shape(a,...(read ? ['text','sha256'] : ['sha256'])) && typeof a.sha256 === 'string' &&
    SHA.test(a.sha256) && (!read || text(a.text));
}
export const RECEIPT = /^[A-Za-z0-9_-]{1,64}$/;
