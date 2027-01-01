import assert from 'node:assert/strict';
import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { test } from 'node:test';

const get = () => import('./consent.mjs');
const host = 'urn:uuid:430958c8-d813-4c6c-ba4f-bc71db2f77aa';
const id = 'oaiapp_fixture';
const payload = x => Buffer.from(JSON.stringify(x)).toString('base64url');
const now = 1234567;

test('browser callback is loopback-only and consumes only its own authorization', async () => {
  const { browserGrant } = await get();
  let navigation;
  const navigate = async url => {
    const redirect = new URL(url.searchParams.get('redirect_uri'));
    assert.equal(redirect.hostname, '127.0.0.1');
    const bad = await fetch(`${redirect.href}?state=wrong&code=must-not-exchange&client_id=${id}`);
    assert.equal(bad.status, 400);
    assert.doesNotMatch(await bad.text(), /must-not-exchange/);
    redirect.search = new URLSearchParams({ state: url.searchParams.get('state'), code: 'fixture-only', client_id: id });
    const good = await fetch(redirect);
    assert.equal(good.status, 200);
    assert.equal(good.headers.get('cache-control'), 'no-store');
    assert.doesNotMatch(await good.text(), /fixture-only/);
  };
  const result = await browserGrant(host, undefined, url => (navigation = navigate(url)));
  await navigation;
  assert.equal(result.grant.get('code'), 'fixture-only');
  assert.equal(result.grant.get('redirect_uri'), result.txn.redirect);
});

test('official registration and subsequent authorization bind host, challenge, nonce, and issued client', async () => {
  const { prepare, callback } = await get();
  const txn = prepare(1455, host);
  assert.equal(txn.url.origin + txn.url.pathname, 'https://auth.openai.com/api/accounts/authorize');
  assert.equal(txn.url.searchParams.get('client_id'), 'dynamic_agent_client');
  assert.equal(txn.url.searchParams.get('ext_agent_host_id'), host);
  assert.equal(txn.url.searchParams.get('agent_name_hint'), 'Routewise Factory');
  assert.equal(txn.url.searchParams.get('code_challenge_method'), 'S256');
  assert.equal(txn.url.searchParams.get('code_challenge'), createHash('sha256').update(txn.verifier).digest('base64url'));
  assert.equal(txn.url.searchParams.get('nonce'), txn.nonce);
  assert.equal(txn.url.searchParams.get('resource'), 'https://api.openai.com/v1');
  const base = `/auth/callback?state=${txn.state}`;
  for (const url of [base + '&error=access_denied', base + '&code=c', base + '&code=c&state=duplicate', '/auth/callback?state=wrong&code=c']) {
    assert.throws(() => callback(txn, url));
  }
  const grant = callback(txn, base + `&code=fixture&client_id=${id}`);
  assert.deepEqual(Object.fromEntries(grant), { grant_type: 'authorization_code', client_id: id,
    code: 'fixture', code_verifier: txn.verifier, redirect_uri: 'http://127.0.0.1:1455/auth/callback', resource: 'https://api.openai.com/v1' });
  const next = prepare(1855, host, id);
  assert.equal(next.url.searchParams.get('client_id'), id);
  assert.equal(next.url.searchParams.has('agent_name_hint'), false);
  assert.notEqual(next.state, txn.state);
  assert.throws(() => callback(next, `/auth/callback?state=${next.state}&code=c&client_id=oaiapp_other`));
});

test('lease requires a signed, account-bound ID token and an actual direct grant; never stores refresh or ID token', async () => {
  const { issueLease, prepare } = await get();
  const txn = prepare(1455, host, id);
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const jwks = { keys: [{ ...publicKey.export({ format: 'jwk' }), use: 'sig', alg: 'RS256', kid: 'test' }] };
  const jwt = claims => {
    const message = `${payload({ alg: 'RS256', kid: 'test' })}.${payload(claims)}`;
    return `${message}.${sign('RSA-SHA256', Buffer.from(message), privateKey).toString('base64url')}`;
  };
  const iss = 'https://auth.openai.com';
  const scope = 'openid profile email offline_access resource.invoke chatgpt.tokens.use.direct';
  const identity = { iss, aud: id, exp: now + 600, nonce: txn.nonce, sub: 'fixture-sub' };
  const data = { id_token: jwt(identity), token_type: 'Bearer', scope, expires_in: 600, refresh_token: 'unused-fixture',
    access_token: jwt({ iss, aud: 'https://api.openai.com/v1', client_id: id, sub: identity.sub, scope, exp: now + 600, nbf: now - 1 }) };
  const lease = issueLease(data, jwks, txn, id, identity.sub, now);
  assert.equal(lease.expires_at, now + 600);
  assert.deepEqual(Object.keys(lease).sort(), ['access_token', 'client_id', 'expires_at', 'scopes', 'subject']);
  for (const claims of [{ aud: 'wrong' }, { iss: 'wrong' }, { nonce: 'wrong' }, { exp: now }, { sub: 'wrong' }]) {
    assert.throws(() => issueLease({ ...data, id_token: jwt({ ...identity, ...claims }) }, jwks, txn, id, identity.sub, now));
  }
  const segments = data.id_token.split('.');
  segments[2] = (segments[2].startsWith('A') ? 'B' : 'A') + segments[2].slice(1);
  assert.throws(() => issueLease({ ...data, id_token: segments.join('.') }, jwks, txn, id, identity.sub, now));
  for (const change of [{ scope: 'openid profile email' }, { access_token: 'sk-not-a-lease' }]) {
    assert.throws(() => issueLease({ ...data, ...change }, jwks, txn, id, identity.sub, now));
  }
});
