// sc-server manages device registrations. Only the current FCM registration
// token crosses this boundary. The relay fixes the destination and payload.
const encoder = new TextEncoder();
const oauth = 'https://oauth2.googleapis.com/token';
const scope = 'https://www.googleapis.com/auth/firebase.messaging';
const tokens = new Map();
const bodyLimit = 4096;
const sha256 = value => crypto.subtle.digest('SHA-256', encoder.encode(value));

async function digest(value) {
  const bytes = await sha256(value);
  return Array.from(new Uint8Array(bytes), n => n.toString(16).padStart(2, '0')).join('');
}

async function authorized(header, secret) {
  const match = /^Bearer ([^\s,]+)$/i.exec(header || '');
  if (!match || !secret) return false;
  const keys = secret.trim().startsWith('[') ? JSON.parse(secret) : secret.split(',');
  const received = await sha256(match[1]);
  let valid = false;
  for (const key of keys) {
    if (typeof key !== 'string' || !key.trim()) continue;
    // Compare every key during rotation, even after the first match.
    valid = crypto.subtle.timingSafeEqual(received, await sha256(key.trim())) || valid;
  }
  return valid;
}

async function registrationToken(request) {
  if (!request.body || Number(request.headers.get('Content-Length')) > bodyLimit) return null;
  const bytes = new Uint8Array(bodyLimit);
  let length = 0;
  const reader = request.body.getReader();
  for (;;) {
    const {done, value} = await reader.read();
    if (done) break;
    if (length + value.byteLength > bodyLimit) {
      await reader.cancel();
      return null;
    }
    bytes.set(value, length);
    length += value.byteLength;
  }
  const text = new TextDecoder('utf-8', {fatal: true}).decode(bytes.subarray(0, length));
  // A one-field token object contains no comma. JSON.parse alone would
  // silently accept duplicate "token" fields and use the last value.
  if (text.includes(',')) return null;
  const body = JSON.parse(text);
  if (typeof body?.token !== 'string' || Object.keys(body).length !== 1) return null;
  return /^[A-Za-z0-9:._-]{1,2048}$/.test(body.token) ? body.token : null;
}

function base64url(bytes) {
  return btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}

function encode(value) {
  return base64url(encoder.encode(JSON.stringify(value)));
}

async function accessToken(cacheKey, account) {
  const now = Math.floor(Date.now() / 1000);
  const cached = tokens.get(cacheKey);
  if (cached && now < cached.expires) return cached.token;
  const pem = account.private_key.replace(/-----[A-Z ]+-----|\s/g, '');
  const key = await crypto.subtle.importKey('pkcs8',
    Uint8Array.from(atob(pem), c => c.charCodeAt(0)),
    {name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256'}, false, ['sign']);
  const header = encode({alg: 'RS256', typ: 'JWT', kid: account.private_key_id});
  const payload = encode({iss: account.client_email, scope, aud: oauth, iat: now, exp: now + 3600});
  const input = header + '.' + payload;
  const signature = await crypto.subtle.sign('RSASSA-PKCS1-v1_5', key, encoder.encode(input));
  // Workers supports manual redirects at the template's compatibility date.
  // Treat any 3xx like other upstream errors, without forwarding credentials.
  const response = await fetch(oauth, {
    method: 'POST', redirect: 'manual',
    body: new URLSearchParams({
      grant_type: 'urn:ietf:params:oauth:grant-type:jwt-bearer',
      assertion: input + '.' + base64url(new Uint8Array(signature))
    })
  });
  if (!response.ok) throw new Error('OAuth refused');
  const {access_token: token, expires_in: ttl} = await response.json();
  if (typeof token !== 'string' || !token || !Number.isFinite(ttl)) throw new Error('Invalid OAuth response');
  tokens.set(cacheKey, {token, expires: now + ttl - 60});
  return token;
}

function reply(status) {
  return new Response(null, {status, headers: {'Cache-Control': 'no-store'}});
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.protocol !== 'https:' || url.pathname !== '/v1/wake') return reply(404);
    if (request.method !== 'POST') return reply(405);
    if (url.search) return reply(400);
    try {
      if (!await authorized(request.headers.get('Authorization'), env.RELAY_AUTH_TOKEN)) return reply(401);
      const token = await registrationToken(request).catch(() => null);
      if (!token) return reply(400);
      const {success} = await env.WAKE_LIMIT.limit({key: await digest(token)});
      if (!success) return reply(429);

      const account = JSON.parse(env.FCM_SERVICE_ACCOUNT);
      const project = account.project_id;
      if (typeof project !== 'string' || !/^[a-z0-9-]+$/.test(project)) return reply(502);
      const cacheKey = `${project}:${account.client_email}:${account.private_key_id}`;
      const bearer = await accessToken(cacheKey, account);
      const sent = await fetch('https://fcm.googleapis.com/v1/projects/' + project + '/messages:send', {
        method: 'POST', redirect: 'manual',
        headers: {Authorization: 'Bearer ' + bearer, 'Content-Type': 'application/json'},
        body: JSON.stringify({message: {
          token, data: {v: '1', type: 'sync'},
          android: {priority: 'HIGH', ttl: '60s', collapse_key: 'sc_sync'}
        }})
      });
      if (sent.status === 401) tokens.delete(cacheKey);
      if (sent.status === 404) return reply(410);
      return reply(sent.ok ? 204 : 502);
    } catch {
      // Keep provider errors, registration tokens and keys out of responses/logs.
      return reply(502);
    }
  }
};
