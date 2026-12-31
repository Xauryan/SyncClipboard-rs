import assert from 'node:assert/strict';
import {createHash, generateKeyPairSync, verify} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';

const source = await readFile(new URL('worker.js', import.meta.url));
const {default: worker} = await import('data:text/javascript;base64,' + source.toString('base64'));
const cap = 'a'.repeat(64);
const hash = value => createHash('sha256').update(value).digest('hex');
const devices = {[hash(cap)]: 'registered-device'};
const url = 'https://relay.example.org/v1/wake';
const send = (env, {path = url, ...init} = {}) => worker.fetch(new Request(path, {
  method: 'POST', headers: {Authorization: 'Bearer ' + cap}, ...init
}), env);

test('rejects unknown or revoked capabilities, content, query parameters and excess wakes before OAuth', async t => {
  const network = t.mock.method(globalThis, 'fetch', () => { throw new Error('unexpected network request'); });
  const env = {FCM_DEVICES: JSON.stringify(devices), WAKE_LIMIT: {limit: () => ({success: false})}};
  for (const [options, status] of [
    [{method: 'GET'}, 405], [{path: url + '/other'}, 404], [{path: url + '?token=other'}, 400],
    [{body: '{"v":"1","type":"sync"}'}, 400], [{body: 'clipboard text'}, 400],
    [{headers: {}}, 401], [{headers: {Authorization: 'Bearer ' + 'b'.repeat(64)}}, 401],
    [{}, 429]
  ]) {
    assert.equal((await send(env, options)).status, status);
  }
  env.FCM_DEVICES = '{}';
  assert.equal((await send(env)).status, 401);
  assert.equal(network.mock.callCount(), 0);
});

test('signs an RS256 assertion locally and always sends exactly the bound sync payload', async t => {
  const {privateKey, publicKey} = generateKeyPairSync('rsa', {modulusLength: 2048});
  const env = {
    FCM_DEVICES: JSON.stringify(devices),
    FCM_SERVICE_ACCOUNT: JSON.stringify({
      private_key: privateKey.export({type: 'pkcs8', format: 'pem'}),
      private_key_id: 'key-id', client_email: 'sender@example.org', project_id: 'sample'
    }),
    WAKE_LIMIT: {limit: t.mock.fn(() => ({success: true}))}
  };
  const network = t.mock.method(globalThis, 'fetch', async url => {
    if (url === 'https://oauth2.googleapis.com/token') {
      return Response.json({access_token: 'short-lived', expires_in: 3600});
    }
    return Response.json({name: 'internal-only'});
  });
  const sent = await send(env);
  assert.equal(sent.status, 204);
  assert.equal(await sent.text(), '');
  assert.deepEqual(env.WAKE_LIMIT.limit.mock.calls[0].arguments, [{key: hash('registered-device')}]);
  assert.equal(network.mock.callCount(), 2);
  const [[oauth, auth], [endpoint, push]] = network.mock.calls.map(c => c.arguments);
  assert.equal(oauth, 'https://oauth2.googleapis.com/token');
  const [header, payload, signature] = auth.body.get('assertion').split('.');
  const parse = str => JSON.parse(Buffer.from(str, 'base64url').toString());
  assert.deepEqual(parse(header), {alg: 'RS256', typ: 'JWT', kid: 'key-id'});
  const claims = parse(payload);
  assert.equal(claims.iss, 'sender@example.org');
  assert.equal(claims.aud, oauth);
  assert.equal(claims.scope, 'https://www.googleapis.com/auth/firebase.messaging');
  assert.equal(claims.exp - claims.iat, 3600);
  assert.ok(verify('RSA-SHA256', Buffer.from(header + '.' + payload), publicKey, Buffer.from(signature, 'base64url')));
  assert.equal(endpoint, 'https://fcm.googleapis.com/v1/projects/sample/messages:send');
  assert.equal(push.headers.Authorization, 'Bearer short-lived');
  assert.deepEqual(JSON.parse(push.body), {message: {token: 'registered-device', data: {v: '1', type: 'sync'}}});

  network.mock.mockImplementationOnce(() => new Response('sensitive error', {status: 401}));
  const rejected = await send(env);
  assert.equal(rejected.status, 502);
  assert.equal(await rejected.text(), '');
  assert.equal(network.mock.callCount(), 3); // Reused the cached OAuth token.
  assert.equal((await send(env)).status, 204);
  assert.equal(network.mock.callCount(), 5); // Refreshed after 401.
  env.FCM_DEVICES = '{}';
  assert.equal((await send(env)).status, 401);
  assert.equal(network.mock.callCount(), 5);
});
