import {test} from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {gzipSync} from 'node:zlib';

const file = name => readFile(new URL(name, import.meta.url));
const js = await file('app.js');
const {qrMatrix, qrSvg, render, request, mutation, language, revealDelay} =
  await import('data:text/javascript;base64,' + js.toString('base64'));

const uri = 'syncclip://pair?v=2&sid=' + 'a'.repeat(32) + '&ep=192.0.2.1:8765'
  + '&pin=' + 'A'.repeat(43) + '&tok=' + 'B'.repeat(42) + 'A&mode=plain';
const policy = {enabled: false, max_items: 5000, retention_days: 90, trash_days: 7,
  protect_starred: true, protect_pinned: true, policy_rev: 4};
const user = {id: 'me', username: 'Lin', role: 'member', used_bytes: 32, quota_bytes: 64};
const space = {id: 'first', name: 'Home', mode: 'plain', policy, endpoint: 'localhost:8765',
  devices: [{id: 'a/b', name: '"><img src=x>'}, {id: 'b', name: 'second', revoked: true}]};
const admin = {used_bytes: 50, quota_bytes: null, disk_total_bytes: 80, disk_used_bytes: 77,
  policy, accounts: [user, {...user, id: 'other', username: 'Robin', disabled: true}]};
const member = {session: {user, spaces: [space, {...space, id: 'second', mode: 'encrypted'}], admin}};
const owner = {session: {...member.session, user: {...user, role: 'admin'}}, page: 'admin'};

test('QR matrix fixtures checked against an independent encoder and ZXing decode', () => {
  for (const [value, size, hash] of [
    ['SyncClipboard', 21, '5116fe70394fece9837f32f12273a9957a51ae349e45551227b4e4e7b6fc07af'],
    [uri, 49, '5904328bc73547c7ef19659bb648eb9c64188ea2577855089ffe0869e5dcecc1'],
    ['你好😀', 21, '915360920496a886e451539b6217201e98a6579b3f5879e3b00bdfab2e558f7a'],
    ['x'.repeat(2953), 177, '26ab6b9a9dce6209c2e2f30e158bc9907bd2131177155e29fad20ec492012f79'],
  ]) {
    const matrix = qrMatrix(value);
    assert.equal(matrix.length, size);
    assert.ok(matrix.every(row => row.length === size && row.every(bit => bit === 0 || bit === 1)));
    assert.equal(createHash('sha256').update(matrix.flat().join('')).digest('hex'), hash);
  }
  assert.throws(() => qrMatrix('x'.repeat(2954)), RangeError);
  assert.match(qrSvg(uri), /viewBox="0 0 57 57"/);
  assert.doesNotMatch(qrSvg(uri), /syncclip:|href=/);
});

test('login, role, locale, escaping and space-specific controls', () => {
  assert.equal(language('zh-Hant'), 'zh');
  assert.equal(language('fr-CA'), 'en');
  const anonymous = {session: {csrf: 'hidden', user: null}};
  assert.match(render(anonymous, 'zh'), /登录控制台/);
  assert.doesNotMatch(render(anonymous), /hidden|data-op="invite"/);
  const html = render({...member, page: 'admin'});
  assert.doesNotMatch(html, /<img|Robin|data-op="gc"/);
  assert.match(html, /&lt;img/);
  assert.match(html, /value="50" max="100"/);
  assert.equal(html.match(/data-op="revoke"/g).length, 1);
  assert.match(html, /data-op="bridge"/);
  assert.match(render(owner), /Robin/);
  assert.match(render(owner, 'zh'), /物理磁盘/);
  assert.match(render(owner), /data-op="restore"/);
  assert.doesNotMatch(render({...member, session: {...member.session,
    clipboard: 'sensitive-body', private_key: 'private-material'}}), /sensitive-body|private-material/);
});

test('both modes use the advertised retention policy, only plain spaces offer a bridge', () => {
  for (const mode of ['plain', 'encrypted']) {
    for (const advertised of [policy, null, undefined]) {
      const state = {session: {user, spaces: [{...space, mode, policy: advertised}]}};
      const html = render(state);
      assert.equal(html.includes('data-op="policy"'), advertised != null);
      assert.equal(html.includes('data-op="bridge"'), mode === 'plain');
      if (advertised) {
        assert.deepEqual(mutation(state, 'policy', policy), {method: 'PUT', path: '/spaces/first/policy', body: policy});
      } else {
        assert.throws(() => mutation(state, 'policy', policy));
      }
      if (mode === 'encrypted') assert.throws(() => mutation(state, 'bridge'));
      else assert.equal(mutation(state, 'bridge').path, '/spaces/first/bridge-token');
    }
  }
});

test('invite auto-close uses a relative TTL and never instantly closes on a fast clock', () => {
  const now = 10000;
  assert.equal(revealDelay({ttl_ms: 5000, expires_at_ms: 9000}, now), 5000);
  assert.equal(revealDelay({ttl_ms: 3000, expires_at_ms: 12000}, now), 3000);
  assert.equal(revealDelay({expires_at_ms: 12000}, now), 2000);
  for (const result of [null, {}, {expires_at_ms: 9000}, {expires_at_ms: now}, {ttl_ms: 0}]) {
    assert.equal(revealDelay(result, now), null);
  }
});

test('require a nonblank username and sync endpoint before sending', () => {
  const anonymous = {session: {user: null}};
  assert.throws(() => mutation(anonymous, 'login', {username: '  '}), /Blank input/);
  assert.throws(() => mutation(owner, 'create', {username: '   ', quota: ''}), /Blank input/);
  assert.throws(() => mutation(member, 'invite', {endpoint: '  '}), /Blank input/);
  assert.equal(mutation(anonymous, 'login', {username: ' Lin '}).body.username, 'Lin');
});

test('operations allow only expected fields and carry the right space and policy revision', () => {
  assert.deepEqual(mutation(member, 'policy', {...policy, extra: 'ignored', policy_rev: 7}), {
    path: '/spaces/first/policy', method: 'PUT', body: policy});
  assert.deepEqual(mutation(member, 'invite', {endpoint: ' host:8765 ', clipboard: 'ignored'}).body, {endpoint: 'host:8765'});
  assert.equal(mutation(member, 'revoke', {}, 'a/b').path, '/spaces/first/devices/a%2Fb/revoke');
  assert.throws(() => mutation(member, 'gc'));
  assert.throws(() => mutation(owner, 'delete', {}, '..'));
  assert.deepEqual(mutation(owner, 'quota', {quota: '1.25'}, 'other').body, {quota_bytes: 1310720});
  assert.deepEqual(mutation(owner, 'quota', {quota: ''}, 'other').body, {quota_bytes: null});
  assert.deepEqual(mutation(owner, 'disable', {}, 'other').body, {disabled: true});
  assert.deepEqual(mutation(owner, 'restore', {}, 'other').body, {disabled: false});
  assert.equal(mutation(owner, 'delete', {}, 'other').method, 'DELETE');
  assert.equal(mutation(owner, 'reset', {}, 'other').path, '/admin/accounts/other/password');
  assert.equal(mutation(owner, 'defaults', policy).body.policy_rev, 4);
});

test('same-origin headers including pre-login CSRF and no write with absent token', async () => {
  let calls = 0;
  const mock = async (path, init) => {
    calls++;
    assert.ok(path.startsWith('/api/web/'));
    assert.equal(init.credentials, 'same-origin');
    assert.equal(init.mode, 'same-origin');
    assert.equal(init.redirect, 'error');
    assert.equal(init.cache, 'no-store');
    assert.equal(init.headers['X-SC-Web'], '1');
    if (init.method !== 'GET') assert.equal(init.headers['X-CSRF-Token'], 'nonce');
    if (init.body) assert.equal(init.headers['Content-Type'], 'application/json');
    return new Response(null, {status: 204});
  };
  await request('/session', {}, mock);
  for (const method of ['POST', 'PUT', 'PATCH', 'DELETE']) {
    await request('/login', {csrf: 'nonce', method, body: {}}, mock);
    await assert.rejects(request('/login', {method}, mock), /Missing CSRF/);
  }
  assert.equal(calls, 5);
  await assert.rejects(request('/session', {}, async () => new Response('private detail', {status: 403})),
    {message: 'HTTP 403', status: 403});
});

test('three embedded files stay within both size targets', async () => {
  const files = [await file('index.html'), await file('app.css'), js];
  const raw = files.reduce((n, f) => n + f.length, 0);
  const gzip = files.reduce((n, f) => n + gzipSync(f).length, 0);
  console.log({raw, gzip});
  assert.ok(raw < 60 * 1024 && gzip < 25 * 1024);
});
