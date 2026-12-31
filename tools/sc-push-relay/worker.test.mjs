import assert from 'node:assert/strict';
import {createHash, generateKeyPairSync, timingSafeEqual, verify} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';

// Workers exposes this comparison on SubtleCrypto. Node exports it separately.
crypto.subtle.timingSafeEqual ??= timingSafeEqual;
const source = await readFile(new URL('worker.js', import.meta.url));
const {default: worker} = await import('data:text/javascript;base64,' + source.toString('base64'));
const secret = 'shared-server-secret';
const registration = 'abc123:APA91b-Example_token';
const body = JSON.stringify({token: registration});
const hash = value => createHash('sha256').update(value).digest('hex');
const url = 'https://relay.example.org/v1/wake';
const oauth = 'https://oauth2.googleapis.com/token';
const {privateKey, publicKey} = generateKeyPairSync('rsa', {modulusLength: 2048});

function config(project_id) {
  return {
    RELAY_AUTH_TOKEN: secret,
    FCM_SERVICE_ACCOUNT: JSON.stringify({
      private_key: privateKey.export({type: 'pkcs8', format: 'pem'}),
      private_key_id: 'key-id', client_email: 'sender@example.org', project_id
    }),
    WAKE_LIMIT: {limit: () => ({success: true})}
  };
}

function send(env, {path = url, auth = secret, method = 'POST', ...init} = {}) {
  return worker.fetch(new Request(path, {
    method, body: method === 'POST' ? body : null,
    headers: {Authorization: 'Bearer ' + auth, 'Content-Type': 'application/json'}, ...init
  }), env);
}

function simulate(t, status = 200) {
  return t.mock.method(globalThis, 'fetch', async endpoint => endpoint === oauth ?
    Response.json({access_token: 'short-lived', expires_in: 3600}) :
    new Response('provider response must stay private', {status}));
}

test('single shared secret, overlapping rotations and revocation precede per-token limits', async t => {
  const network = simulate(t);
  const env = config('rotation');
  env.WAKE_LIMIT.limit = t.mock.fn(() => ({success: false}));
  assert.equal((await send(env, {headers: {}})).status, 401);
  assert.equal((await send(env, {auth: 'incorrect'})).status, 401);
  assert.equal((await send(env)).status, 429);
  for (const keys of [secret + ', next-key', JSON.stringify([secret, 'next-key'])]) {
    env.RELAY_AUTH_TOKEN = keys;
    assert.equal((await send(env)).status, 429);
    assert.equal((await send(env, {auth: 'next-key'})).status, 429);
  }
  env.RELAY_AUTH_TOKEN = 'next-key';
  assert.equal((await send(env)).status, 401);
  assert.equal(env.WAKE_LIMIT.limit.mock.callCount(), 5);
  for (const call of env.WAKE_LIMIT.limit.mock.calls) assert.deepEqual(call.arguments, [{key: hash(registration)}]);
  assert.equal(network.mock.callCount(), 0);
});

test('only a bounded single-token JSON object reaches the limiter, including streamed requests', async t => {
  const network = simulate(t);
  const env = config('validation');
  env.WAKE_LIMIT.limit = t.mock.fn(() => ({success: false}));
  assert.equal((await send(env, {method: 'GET'})).status, 405);
  assert.equal((await send(env, {path: url + '/other'})).status, 404);
  assert.equal((await send(env, {path: url + '?token=other'})).status, 400);
  for (const invalid of [
    null, '', 'null', '[]', '{}', 'clipboard text', '{"token":"one","token":"two"}',
    '{"token":"valid","data":{"type":"other"}}', '{"token":"valid","project_id":"other"}',
    '{"token":"valid","android":{}}', '{"registration":"other"}', body.padEnd(4097),
    ...[null, 1, true, [], {}, '', ' ', 'a b', 'a/b', 'a\nb', 'x'.repeat(2049)].map(token => JSON.stringify({token}))
  ]) {
    assert.equal((await send(env, {body: invalid})).status, 400);
  }
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(body.padEnd(4096)));
      controller.enqueue(new Uint8Array([32]));
      controller.close();
    }
  });
  assert.equal((await send(env, {body: stream, duplex: 'half'})).status, 400);
  assert.equal(env.WAKE_LIMIT.limit.mock.callCount(), 0);
  assert.equal((await send(env, {body: body.padEnd(4096)})).status, 429);
  assert.equal((await send(env, {body: JSON.stringify({token: 'a'.repeat(2048)})})).status, 429);
  assert.equal(network.mock.callCount(), 0);
});

test('signs RS256 locally and sends the fixed Android wake to the current registration', async t => {
  const env = config('sample-1');
  const network = simulate(t);
  const sent = await send(env);
  assert.equal(sent.status, 204);
  assert.equal(await sent.text(), '');
  const [[endpoint, auth], [fcm, push]] = network.mock.calls.map(c => c.arguments);
  assert.equal(endpoint, oauth);
  assert.equal(auth.redirect, 'manual');
  assert.equal(push.redirect, 'manual');
  const [header, payload, signature] = auth.body.get('assertion').split('.');
  const parse = str => JSON.parse(Buffer.from(str, 'base64url').toString());
  assert.deepEqual(parse(header), {alg: 'RS256', typ: 'JWT', kid: 'key-id'});
  const claims = parse(payload);
  assert.equal(claims.iss, 'sender@example.org');
  assert.equal(claims.aud, oauth);
  assert.equal(claims.scope, 'https://www.googleapis.com/auth/firebase.messaging');
  assert.equal(claims.exp - claims.iat, 3600);
  assert.ok(verify('RSA-SHA256', Buffer.from(header + '.' + payload), publicKey, Buffer.from(signature, 'base64url')));
  assert.equal(fcm, 'https://fcm.googleapis.com/v1/projects/sample-1/messages:send');
  assert.equal(push.headers.Authorization, 'Bearer short-lived');
  assert.deepEqual(JSON.parse(push.body), {message: {
    token: registration, data: {v: '1', type: 'sync'},
    android: {priority: 'HIGH', ttl: '60s', collapse_key: 'sc_sync'}
  }});
  assert.equal((await send({...env}, {body: '{"token":"refreshed"}'})).status, 204);
  assert.equal(network.mock.callCount(), 3);
  assert.equal(JSON.parse(network.mock.calls[2].arguments[1].body).message.token, 'refreshed');
});

test('OAuth cache survives new env objects, isolates account keys and evicts on 401', async t => {
  const env = config('cache');
  const network = simulate(t);
  assert.equal((await send({...env})).status, 204);
  assert.equal((await send({...env})).status, 204);
  assert.equal(network.mock.callCount(), 3);
  const next = {...env, FCM_SERVICE_ACCOUNT: env.FCM_SERVICE_ACCOUNT.replace('key-id', 'rotated-id')};
  assert.equal((await send(next)).status, 204);
  assert.equal(network.mock.callCount(), 5);
  network.mock.mockImplementationOnce(() => new Response('private', {status: 401}));
  const failed = await send({...env});
  assert.equal(failed.status, 502);
  assert.equal(await failed.text(), '');
  assert.equal((await send({...next})).status, 204);
  assert.equal(network.mock.callCount(), 7);
  assert.equal((await send({...env})).status, 204);
  assert.equal(network.mock.callCount(), 9);
  assert.equal(network.mock.calls[7].arguments[0], oauth);
});

test('invalid project never reaches OAuth, only an FCM 404 maps to 410 and provider errors stay private', async t => {
  const network = simulate(t);
  for (const project of ['../other', 'bad/host', '', null, undefined]) {
    assert.equal((await send(config(project))).status, 502);
  }
  assert.equal(network.mock.callCount(), 0);
  const env = config('errors');
  network.mock.mockImplementationOnce(() => new Response('private OAuth error', {status: 404}));
  assert.equal((await send(env)).status, 502);
  assert.equal((await send(env)).status, 204);
  for (const [status, expected] of [[404, 410], [302, 502], [400, 502], [403, 502], [429, 502], [503, 502]]) {
    network.mock.mockImplementationOnce(() => new Response('private FCM error', {status}));
    const result = await send(env);
    assert.equal(result.status, expected);
    assert.equal(await result.text(), '');
  }
});
