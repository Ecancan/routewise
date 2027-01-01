// Operator workstation only; never loaded by the broker or the editor.
import { spawn } from 'node:child_process';
import { createHash, createPublicKey, randomBytes, timingSafeEqual, verify } from 'node:crypto';
import { once } from 'node:events';
import { lstat, realpath, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { request as https } from 'node:https';
import { dirname, isAbsolute } from 'node:path';
import { pathToFileURL } from 'node:url';
import { clientID, issuer, keys, leaseToken, planGrant, privateJSON, resource } from './policy.mjs';

const callbackPath = '/auth/callback';
const tokenURL = `${issuer}/api/accounts/oauth/token`;
const jwksURL = `${issuer}/.well-known/jwks.json`;
const scope = 'openid profile email offline_access resource.invoke chatgpt.tokens.use.direct';
const hostID = value => typeof value === 'string' && /^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(value);

export function prepare(port, host, client) {
  if (!hostID(host) || (client !== undefined && !clientID(client))) throw new Error('invalid registration');
  const [state, nonce, verifier] = [32, 32, 64].map(size => randomBytes(size).toString('base64url'));
  const redirect = `http://127.0.0.1:${port}${callbackPath}`;
  const url = new URL(`${issuer}/api/accounts/authorize`);
  url.search = new URLSearchParams({ client_id: client ?? 'dynamic_agent_client', response_type: 'code', redirect_uri: redirect,
    scope, resource, state, nonce, ext_agent_host_id: host, code_challenge_method: 'S256',
    code_challenge: createHash('sha256').update(verifier).digest('base64url'),
    ...(client ? {} : { agent_name_hint: 'Routewise Factory' }),
  });
  return { url, redirect, state, nonce, verifier, client };
}

export function callback(txn, target) {
  if (!target?.startsWith(`${callbackPath}?`)) throw new Error('unexpected callback');
  const q = new URL(target, txn.redirect).searchParams;
  const state = Buffer.from(q.get('state') ?? '');
  const expected = Buffer.from(txn.state);
  if (q.getAll('state').length !== 1 || state.length !== expected.length || !timingSafeEqual(state, expected)) throw new Error('unmatched state');
  const code = q.get('code');
  const client = q.get('client_id') ?? txn.client;
  if (q.has('error')) throw Object.assign(new Error('authorization denied'), { denied: true });
  if ((q.has('iss') && (q.getAll('iss').length !== 1 || q.get('iss') !== issuer)) ||
      q.getAll('code').length !== 1 || !code || code.length > 2048 || q.getAll('client_id').length > 1 ||
      !clientID(client) || (txn.client && client !== txn.client)) throw new Error('invalid authorization');
  return new URLSearchParams({ grant_type: 'authorization_code', client_id: client, code, code_verifier: txn.verifier,
    redirect_uri: txn.redirect, resource });
}

export function issueLease(data, jwks, txn, client, existingSubject, now = Math.floor(Date.now() / 1000)) {
  const decode = x => JSON.parse(Buffer.from(x, 'base64url'));
  const jwt = data?.id_token;
  if (typeof jwt !== 'string' || jwt.length > 16_384 || !/^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(jwt)) throw new Error('no identity');
  const [head, body, sig] = jwt.split('.');
  const h = decode(head);
  if (h?.alg !== 'RS256' || typeof h.kid !== 'string' || !h.kid || h.crit !== undefined) throw new Error('invalid ID token header');
  const publicKeys = jwks.keys.filter(k => k.kid === h.kid && k.kty === 'RSA' && k.use === 'sig' && k.alg === 'RS256');
  if (publicKeys.length !== 1 || !verify('RSA-SHA256', Buffer.from(`${head}.${body}`),
    createPublicKey({ key: publicKeys[0], format: 'jwk' }), Buffer.from(sig, 'base64url'))) throw new Error('bad ID token signature');
  const p = decode(body);
  if (p.iss !== issuer || !(p.aud === client || (Array.isArray(p.aud) && p.aud.length === 1 && p.aud[0] === client)) ||
      (p.azp !== undefined && p.azp !== client) || !Number.isSafeInteger(p.exp) || p.exp <= now ||
      (p.nbf !== undefined && (!Number.isSafeInteger(p.nbf) || p.nbf > now)) || p.nonce !== txn.nonce ||
      typeof p.sub !== 'string' || !p.sub || (existingSubject && p.sub !== existingSubject)) throw new Error('unmatched ID token');
  const scopes = typeof data.scope === 'string' && data.scope.split(/\s+/);
  if (!planGrant(scopes) || data.token_type?.toLowerCase() !== 'bearer' || !Number.isSafeInteger(data.expires_in) ||
      data.expires_in <= 0 || data.expires_in > 3600) throw new Error('missing direct plan permission');
  const accessExpiry = decode(data.access_token.split('.')[1]).exp;
  const record = { client_id: client, subject: p.sub, scopes, access_token: data.access_token,
    expires_at: Math.min(accessExpiry, now + data.expires_in) };
  leaseToken(record, client, p.sub, now);
  return record;
}

async function oauthJSON(url, form) {
  const body = form?.toString();
  const response = await new Promise((resolve, reject) => {
    const req = https(url, { method: body ? 'POST' : 'GET', agent: false, rejectUnauthorized: true, signal: AbortSignal.timeout(15_000),
      ...(body && { headers: { 'Content-Type': 'application/x-www-form-urlencoded', 'Content-Length': Buffer.byteLength(body) } }),
    }, resolve);
    req.on('error', reject);
    req.end(body);
  });
  try {
    if (response.statusCode !== 200) throw new Error('authorization endpoint refused request');
    const chunks = [];
    let bytes = 0;
    for await (const part of response) {
      bytes += part.length;
      if (bytes > 65_536) throw new Error('authorization response too large');
      chunks.push(part);
    }
    return JSON.parse(Buffer.concat(chunks));
  } finally { response.destroy(); }
}

function launchBrowser(url) {
  const opener = { darwin: '/usr/bin/open', linux: '/usr/bin/xdg-open' }[process.platform];
  if (!opener || !process.stdin.isTTY || !process.stdout.isTTY) throw new Error('local interactive browser required');
  const launch = spawn(opener, [url.href], { stdio: 'ignore' });
  return once(launch, 'exit').then(([status]) => { if (status !== 0) throw new Error('cannot open browser'); });
}

export async function browserGrant(host, existingClient, launch = launchBrowser) {
  let settle;
  const result = new Promise(resolve => { settle = resolve; });
  let txn;
  let used = false;
  const server = createServer({ maxHeaderSize: 8192, requestTimeout: 5000, headersTimeout: 5000, connectionsCheckingInterval: 500 }, (req, res) => {
    let grant;
    if (!used && txn && req.method === 'GET' && req.headers.host === new URL(txn.redirect).host) {
      try { grant = callback(txn, req.url); } catch (err) {
        if (err.denied) { used = true; settle(null); }
      }
    }
    res.writeHead(grant ? 200 : 400, { 'Content-Type': 'text/plain', 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer', Connection: 'close' });
    res.end(grant ? 'Authorization returned. Check the local terminal for validation result.' : 'Authorization callback refused.');
    if (grant) { used = true; settle(grant); }
  });
  server.maxConnections = 8;
  server.on('clientError', (_, socket) => socket.destroy());
  server.listen(0, '127.0.0.1');
  const timer = setTimeout(() => settle(null), 600_000);
  try {
    await once(server, 'listening');
    txn = prepare(server.address().port, host, existingClient);
    Promise.resolve(launch(txn.url)).catch(() => settle(null));
    const grant = await result;
    if (!grant) throw new Error('no consent');
    return { grant, txn };
  } finally { clearTimeout(timer); server.close(); server.closeIdleConnections(); }
}

async function main() {
  if (process.argv.length !== 4 || !process.getuid || process.getuid() === 0) throw new Error('operator config required');
  if (process.env.NODE_DEBUG || process.env.NODE_OPTIONS || process.env.SSLKEYLOGFILE || process.env.NODE_TLS_REJECT_UNAUTHORIZED) throw new Error('unsafe runtime environment');
  const cfg = await privateJSON(process.argv[2]);
  if (!keys(cfg, ['staging', 'eligibility_approved', 'host_id', 'client_id', 'subject']) || cfg.staging !== true || cfg.eligibility_approved !== true || !hostID(cfg.host_id) ||
      ((cfg.client_id !== undefined || cfg.subject !== undefined) && (!clientID(cfg.client_id) || typeof cfg.subject !== 'string' || !cfg.subject))) throw new Error('unapproved enrollment');
  const file = process.argv[3];
  const parent = dirname(file);
  if (!isAbsolute(file) || parent !== await realpath(parent)) throw new Error('invalid lease path');
  const dir = await lstat(parent);
  if (!dir.isDirectory() || dir.uid !== process.getuid() || (dir.mode & 0o777) !== 0o700) throw new Error('private lease directory required');
  await lstat(file).then(() => { throw new Error('existing lease'); }, err => { if (err.code !== 'ENOENT') throw err; });
  process.stdout.write('Continue with ChatGPT — select the separately approved Routewise Factory staging account and workspace.\n');
  const { grant, txn } = await browserGrant(cfg.host_id, cfg.client_id);
  const data = await oauthJSON(tokenURL, grant);
  const now = Math.floor(Date.now() / 1000);
  const client = grant.get('client_id');
  // Exactly the attempt nonce sent to OpenAI; never taken from the callback or token.
  const record = issueLease(data, await oauthJSON(jwksURL), txn, client, cfg.subject, now);
  await writeFile(file, JSON.stringify(record), { flag: 'wx', mode: 0o600 });
  process.stdout.write('Validated the staging plan grant locally. Nothing has been transferred or activated.\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { await main(); } catch { process.stderr.write('Factory consent did not produce a lease.\n'); process.exitCode = 1; }
}
