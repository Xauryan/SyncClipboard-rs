// One capability authorizes a single preconfigured installation. No caller
// input is used to build the OAuth claims, destination URL or FCM message.
const encoder = new TextEncoder();
const oauth = 'https://oauth2.googleapis.com/token';
const scope = 'https://www.googleapis.com/auth/firebase.messaging';
const tokens = new WeakMap();

async function digest(value) {
  const bytes = await crypto.subtle.digest('SHA-256', encoder.encode(value));
  return Array.from(new Uint8Array(bytes), n => n.toString(16).padStart(2, '0')).join('');
}

function base64url(bytes) {
  return btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}

function encode(value) {
  return base64url(encoder.encode(JSON.stringify(value)));
}

async function accessToken(env, account) {
  const now = Math.floor(Date.now() / 1000);
  const cached = tokens.get(env);
  if (cached && now < cached.expires) return cached.token;
  const pem = account.private_key.replace(/-----[A-Z ]+-----|\s/g, '');
  const key = await crypto.subtle.importKey('pkcs8',
    Uint8Array.from(atob(pem), c => c.charCodeAt(0)),
    {name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256'}, false, ['sign']);
  const header = encode({alg: 'RS256', typ: 'JWT', kid: account.private_key_id});
  const payload = encode({iss: account.client_email, scope, aud: oauth, iat: now, exp: now + 3600});
  const input = header + '.' + payload;
  const signature = await crypto.subtle.sign('RSASSA-PKCS1-v1_5', key, encoder.encode(input));
  const response = await fetch(oauth, {
    method: 'POST', redirect: 'error',
    body: new URLSearchParams({
      grant_type: 'urn:ietf:params:oauth:grant-type:jwt-bearer',
      assertion: input + '.' + base64url(new Uint8Array(signature))
    })
  });
  if (!response.ok) throw new Error('OAuth refused');
  const {access_token: token, expires_in: ttl} = await response.json();
  if (typeof token !== 'string' || !token || !Number.isFinite(ttl)) throw new Error('Invalid OAuth response');
  tokens.set(env, {token, expires: now + ttl - 60});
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
    if (url.search || request.body !== null) return reply(400);
    const match = /^Bearer ([a-f0-9]{64})$/.exec(request.headers.get('Authorization') || '');
    if (!match) return reply(401);
    try {
      const devices = JSON.parse(env.FCM_DEVICES);
      const token = devices[await digest(match[1])];
      if (typeof token !== 'string' || !token) return reply(401);
      const {success} = await env.WAKE_LIMIT.limit({key: await digest(token)});
      if (!success) return reply(429);

      const account = JSON.parse(env.FCM_SERVICE_ACCOUNT);
      const bearer = await accessToken(env, account);
      const project = encodeURIComponent(account.project_id);
      const sent = await fetch('https://fcm.googleapis.com/v1/projects/' + project + '/messages:send', {
        method: 'POST', redirect: 'error',
        headers: {Authorization: 'Bearer ' + bearer, 'Content-Type': 'application/json'},
        body: JSON.stringify({message: {token, data: {v: '1', type: 'sync'}}})
      });
      if (sent.status === 401) tokens.delete(env);
      return reply(sent.ok ? 204 : 502);
    } catch {
      // Keep provider errors, registration tokens and keys out of responses/logs.
      return reply(502);
    }
  }
};
