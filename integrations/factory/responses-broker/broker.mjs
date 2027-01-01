import { once } from 'node:events';
import { chmod, realpath, stat } from 'node:fs/promises';
import { createServer } from 'node:http';
import { request as https } from 'node:https';
import { dirname, isAbsolute } from 'node:path';
import { StringDecoder } from 'node:string_decoder';
import { pathToFileURL } from 'node:url';
import { keys, leaseToken, privateJSON, resource, responseBody } from './policy.mjs';

const defaults = { inputBytes: 256 * 1024, outputBytes: 2 * 1024 * 1024, requests: 20, deadlineMs: 90_000, ingressMs: 8_000 };
const path = '/v1/responses';
const transport = `${resource}/responses`;
const sse = 'text/event-stream';
const quotaCodes = ['subscription_sharing_usage_limit_exceeded', 'subscription_sharing_usage_unavailable', 'subscription_sharing_user_not_eligible'];
const mime = (value, expected) => value?.split(';', 1)[0].trim().toLowerCase() === expected;

export async function openAIResponse(body, token, signal, request = https) {
  return new Promise((resolve, reject) => {
    const req = request(transport, { method: 'POST', agent: false, signal, rejectUnauthorized: true, maxHeaderSize: 16_384,
      headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json', Accept: sse, 'Content-Length': Buffer.byteLength(body) },
    }, resolve);
    req.on('error', reject);
    req.end(body);
  });
}

function reject(res, status, code) {
  res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store', Connection: 'close' });
  res.end(JSON.stringify({ error: { type: code, code, message: code } }));
}

// Parse complete SSE frames, not TCP chunks. Preserve ordinary frames verbatim.
async function relay(up, res, maxBytes, signal) {
  let bytes = 0;
  let pending = '';
  const decoder = new StringDecoder('utf8');
  const boundary = /\r?\n\r?\n/g;
  for await (const chunk of up) {
    bytes += chunk.length;
    if (bytes > maxBytes) return 'broker_output_limit';
    boundary.lastIndex = Math.max(0, pending.length - 3);
    pending += decoder.write(chunk);
    let start = 0;
    let match;
    while ((match = boundary.exec(pending))) {
      const frame = pending.slice(start, match.index);
      const raw = pending.slice(start, boundary.lastIndex);
      start = boundary.lastIndex;
      const lines = frame.split(/\r?\n/);
      const parts = lines.filter(l => l.startsWith('data:')).map(l => l.slice(5).replace(/^ /, ''));
      if (!parts.length) continue; // No comments or unknown directives are emitted by the broker.
      let event;
      try { event = JSON.parse(parts.join('\n')); } catch { return 'broker_incomplete'; }
      const eventNames = lines.filter(l => l.startsWith('event:')).map(l => l.slice(6).trim());
      if (typeof event?.type !== 'string' || (eventNames.length && (eventNames.length !== 1 || eventNames[0] !== event.type))) return 'broker_incomplete';
      if (['error', 'response.failed', 'response.incomplete'].includes(event.type)) {
        const code = event.response?.error?.code ?? event.code;
        return quotaCodes.includes(code) ? code : 'broker_incomplete';
      }
      if (!res.write(raw)) await once(res, 'drain', { signal });
      if (event.type === 'response.completed') return null;
    }
    pending = pending.slice(start);
  }
  return 'broker_incomplete';
}

export async function listen(socket, { model, accessToken, upstream = openAIResponse, limits = {} }) {
  const cfg = { ...defaults, ...limits };
  if (!isAbsolute(socket)) throw new Error('socket path');
  const parent = dirname(socket);
  const dir = await stat(parent);
  if (parent !== await realpath(parent) || !dir.isDirectory() || dir.uid !== process.getuid() || (dir.mode & 0o027)) throw new Error('unsafe socket directory');
  let active = false;
  let used = 0;
  let suspended = false;
  const server = createServer({ maxHeaderSize: 8192, headersTimeout: cfg.ingressMs, requestTimeout: cfg.ingressMs,
    connectionsCheckingInterval: 500, keepAliveTimeout: 1 }, async (req, res) => {
    if (req.url !== path) return reject(res, 404, 'broker_route');
    if (req.method !== 'POST') return reject(res, 405, 'broker_method');
    if (!mime(req.headers['content-type'], 'application/json') || req.headers['content-encoding']) return reject(res, 415, 'broker_media');
    if (Number(req.headers['content-length']) > cfg.inputBytes) return reject(res, 413, 'broker_input_limit');
    if (active || suspended || used >= cfg.requests) return reject(res, 429, 'broker_budget');
    active = true;
    const ctrl = new AbortController();
    const { signal } = ctrl;
    let up;
    let ingress = true;
    let failure = 'broker_upstream';
    const timer = setTimeout(() => {
      failure = 'broker_timeout';
      ctrl.abort();
      if (ingress || res.writableNeedDrain) res.destroy();
    }, cfg.deadlineMs);
    const ingressTimer = setTimeout(() => res.destroy(), cfg.ingressMs);
    signal.addEventListener('abort', () => up?.destroy(), { once: true });
    res.once('close', () => ctrl.abort());
    try {
      const chunks = [];
      let bytes = 0;
      for await (const chunk of req.iterator({ destroyOnReturn: false })) {
        bytes += chunk.length;
        if (bytes > cfg.inputBytes) return reject(res, 413, 'broker_input_limit');
        chunks.push(chunk);
      }
      clearTimeout(ingressTimer);
      ingress = false;
      let body;
      try { body = responseBody(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks))), model); } catch { /* malformed */ }
      if (!body) return reject(res, 400, 'broker_policy');
      let token;
      try { token = accessToken(); } catch { /* fail closed */ }
      if (!token || signal.aborted) return reject(res, 503, 'broker_auth');
      used++;
      up = await upstream(body, token, signal);
      if (signal.aborted) return;
      const code = up.statusCode;
      if ([401, 403, 429].includes(code)) {
        suspended = true;
        return reject(res, code, 'broker_plan_unavailable');
      }
      if (code !== 200 || !mime(up.headers['content-type'], sse) || up.headers['content-encoding']) return reject(res, 502, 'broker_upstream');
      res.writeHead(200, { 'Content-Type': sse, 'Cache-Control': 'no-store', Connection: 'close' });
      res.flushHeaders();
      failure = await relay(up, res, cfg.outputBytes, signal);
    } catch { /* Never log client or upstream errors. */ }
    finally {
      clearTimeout(timer);
      clearTimeout(ingressTimer);
      up?.destroy();
      if (quotaCodes.includes(failure)) suspended = true;
      if (!res.writableEnded && !res.destroyed) {
        if (!res.headersSent) reject(res, failure === 'broker_timeout' ? 504 : 502, failure);
        else if (failure) res.end(`event: error\ndata: ${JSON.stringify({ type: 'error', code: failure, message: failure })}\n\n`);
        else res.end();
      }
      active = false;
    }
  });
  server.maxConnections = 8;
  server.maxRequestsPerSocket = 1;
  server.on('checkContinue', (_, res) => reject(res, 417, 'broker_expect'));
  server.on('checkExpectation', (_, res) => reject(res, 417, 'broker_expect'));
  server.on('connect', (_, conn) => conn.destroy());
  server.on('upgrade', (_, conn) => conn.destroy());
  server.on('clientError', (_, conn) => conn.destroy());
  server.setTimeout(cfg.ingressMs, conn => {
    // Header/keep-alive idle sockets only; a running SSE uses its absolute deadline.
    if (!conn.__factoryRequest) conn.destroy();
  });
  server.prependListener('request', (req) => { req.socket.__factoryRequest = true; });
  const previous = process.umask(0o177);
  try { server.listen({ path: socket, backlog: 8 }); } finally { process.umask(previous); }
  await once(server, 'listening');
  try { await chmod(socket, 0o660); } catch (err) { server.close(); throw err; }
  return server;
}

async function main() {
  if (process.argv.length !== 3 || !process.getuid || process.getuid() === 0) throw new Error('staging only');
  if (process.env.NODE_DEBUG || process.env.NODE_OPTIONS || process.env.SSLKEYLOGFILE || process.env.NODE_TLS_REJECT_UNAUTHORIZED) throw new Error('unsafe runtime environment');
  const cfg = await privateJSON(process.argv[2]);
  if (!keys(cfg, ['staging', 'eligibility_approved', 'plan_credits_disabled', 'model', 'socket', 'lease', 'client_id', 'subject']) ||
      cfg.staging !== true || cfg.eligibility_approved !== true || cfg.plan_credits_disabled !== true ||
      typeof cfg.model !== 'string' || !/^[a-z0-9][a-z0-9.-]{0,63}$/.test(cfg.model)) throw new Error('staging policy');
  const record = await privateJSON(cfg.lease);
  const accessToken = () => leaseToken(record, cfg.client_id, cfg.subject);
  accessToken();
  const server = await listen(cfg.socket, { model: cfg.model, accessToken });
  server.on('error', () => { process.stderr.write('Factory Responses broker stopped.\n'); process.exit(1); });
  for (const sig of ['SIGINT', 'SIGTERM']) process.once(sig, () => { server.close(); server.closeAllConnections(); });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { await main(); } catch { process.stderr.write('Factory Responses broker refused startup.\n'); process.exitCode = 1; }
}
