// QR Model 2, byte mode, level L. Everything (including Reed-Solomon
// parity and mask selection) stays local to this tab.
const parityBytes = [0, 7,10,15,20,26,18,20,24,30,18,20,24,26,30,22,24,28,30,28,28,
  28,28,30,30,26,28,30,30,30,30,30,30,30,30,30,30,30,30,30,30];
const blockCount = [0, 1,1,1,1,1,2,2,2,2,4,4,4,4,4,6,6,6,6,7,8,
  8,9,9,10,12,12,12,13,14,15,16,17,18,19,19,20,21,22,24,25];

function multiply(x, y) {
  let value = 0;
  while (y) {
    if (y & 1) value ^= x;
    x = (x << 1) ^ (x & 128 ? 0x11d : 0);
    y >>= 1;
  }
  return value;
}

function interleave(data, blocks, degree) {
  const generator = [1];
  for (let i = 0, root = 1; i < degree; i++, root = multiply(root, 2)) {
    generator.push(0);
    for (let j = i + 1; j > 0; j--) generator[j] ^= multiply(generator[j-1], root);
  }
  const short = Math.floor(data.length / blocks);
  const chunks = [], parity = [];
  for (let b = 0, start = 0; b < blocks; b++) {
    const length = short + Number(b >= blocks - data.length % blocks);
    const chunk = data.slice(start, start + length);
    start += length;
    chunks.push(chunk);
    const work = new Uint8Array(length + degree);
    work.set(chunk);
    for (let i = 0; i < length; i++) {
      const factor = work[i];
      for (let j = 0; j <= degree; j++) work[i+j] ^= multiply(factor, generator[j]);
    }
    parity.push(work.slice(length));
  }
  const bytes = [];
  for (const group of [chunks, parity]) {
    for (let i = 0; i < group[blocks-1].length; i++) {
      for (const block of group) if (i < block.length) bytes.push(block[i]);
    }
  }
  return bytes;
}

function codewords(value) {
  const data = new TextEncoder().encode(value);
  const eci = data.some(byte => byte >= 128);
  for (let v = 1; v <= 40; v++) {
    const align = Math.floor(v / 7) + 2;
    let cells = (16 * v + 128) * v + 64;
    if (v >= 2) cells -= (25 * align - 10) * align - 55;
    if (v >= 7) cells -= 36;
    const blocks = blockCount[v], degree = parityBytes[v];
    const count = Math.floor(cells / 8) - blocks * degree;
    const lengthBits = v < 10 ? 8 : 16;
    if (4 + lengthBits + data.length * 8 + (eci ? 12 : 0) > count * 8) continue;
    const stream = new Uint8Array(count);
    let pos = 0;
    function emit(bits, n) {
      for (let i = n-1; i >= 0; i--, pos++) stream[pos >> 3] |= ((bits >> i) & 1) << (7 - pos % 8);
    }
    if (eci) { emit(7, 4); emit(26, 8); } // ECI 26, UTF-8
    emit(4, 4);
    emit(data.length, lengthBits);
    for (const byte of data) emit(byte, 8);
    const pad = Math.ceil(Math.min(pos + 4, count * 8) / 8);
    for (let i = pad; i < count; i++) stream[i] = (i - pad) % 2 ? 0x11 : 0xec;
    return {v, align, bytes: interleave(stream, blocks, degree)};
  }
  throw new RangeError('QR capacity exceeded');
}

const masks = [
  (x, y) => (x + y) % 2,
  (x, y) => y % 2,
  (x, y) => x % 3,
  (x, y) => (x + y) % 3,
  (x, y) => (Math.floor(y / 2) + Math.floor(x / 3)) % 2,
  (x, y) => (x*y) % 2 + (x*y) % 3,
  (x, y) => ((x*y) % 2 + (x*y) % 3) % 2,
  (x, y) => ((x + y) % 2 + (x*y) % 3) % 2
];

function penalty(matrix) {
  const n = matrix.length;
  let score = 0, dark = 0;
  for (let i = 0; i < n; i++) {
    for (const line of [matrix[i], matrix.map(row => row[i])]) {
      let last = -1, run = 0, pattern = 0;
      for (const cell of line) {
        run = cell === last ? run + 1 : 1;
        last = cell;
        if (run >= 5) score += run === 5 ? 3 : 1;
        pattern = ((pattern << 1) | cell) & 2047;
        if (pattern === 0x05d || pattern === 0x5d0) score += 40;
      }
    }
    for (let j = 0; j < n; j++) {
      const bit = matrix[i][j];
      dark += bit;
      if (i && j && matrix[i-1][j] === bit && matrix[i][j-1] === bit && matrix[i-1][j-1] === bit) score += 3;
    }
  }
  return score + 10 * Math.floor(Math.abs(dark * 20 / (n*n) - 10));
}

function bch(data, poly, bits) {
  let rem = data;
  for (let i = 0; i < bits; i++) rem = (rem << 1) ^ ((rem >> (bits - 1)) * poly);
  return (data << bits) | rem;
}

export function qrMatrix(value) {
  const {v, align, bytes} = codewords(value);
  const n = v * 4 + 17;
  const base = Array.from({length: n}, () => Array(n).fill(null));
  function pattern(cx, cy, radius) {
    for (let y = Math.max(0, cy - radius); y <= Math.min(n-1, cy + radius); y++) {
      for (let x = Math.max(0, cx - radius); x <= Math.min(n-1, cx + radius); x++) {
        const d = Math.max(Math.abs(x - cx), Math.abs(y - cy));
        base[y][x] = Number(radius === 4 ? d !== 2 && d !== 4 : d !== 1);
      }
    }
  }
  for (let i = 0; i < n; i++) base[6][i] = base[i][6] = 1 - i % 2;
  pattern(3, 3, 4);
  pattern(n-4, 3, 4);
  pattern(3, n-4, 4);
  if (v > 1) {
    const step = v === 32 ? 26 : 2 * Math.ceil((n - 13) / (2 * align - 2));
    const centers = [6];
    for (let i = align - 2; i >= 0; i--) centers.push(n - 7 - i * step);
    for (const x of centers) for (const y of centers) {
      if ((x === 6 && (y === 6 || y === n-7)) || (y === 6 && x === n-7)) continue;
      pattern(x, y, 2);
    }
  }
  if (v >= 7) {
    const version = bch(v, 0x1f25, 12);
    for (let i = 0; i < 18; i++) {
      const a = n - 11 + i % 3, b = Math.floor(i / 3);
      base[a][b] = base[b][a] = (version >> i) & 1;
    }
  }
  function format(m, mask) {
    const info = bch(8 | mask, 0x537, 10) ^ 0x5412;
    const bit = i => (info >> i) & 1;
    for (let i = 0; i <= 5; i++) m[i][8] = bit(i);
    m[7][8] = bit(6);
    m[8][8] = bit(7);
    m[8][7] = bit(8);
    for (let i = 9; i < 15; i++) m[8][14-i] = bit(i);
    for (let i = 0; i < 8; i++) m[8][n-1-i] = bit(i);
    for (let i = 8; i < 15; i++) m[n-15+i][8] = bit(i);
    m[n-8][8] = 1;
  }
  format(base, 0);
  const coords = [];
  for (let right = n-1, up = true; right >= 1; right -= 2, up = !up) {
    if (right === 6) right--;
    for (let i = 0; i < n; i++) {
      const y = up ? n-1-i : i;
      for (const x of [right, right-1]) if (base[y][x] === null) coords.push([x, y]);
    }
  }
  let best, min = Infinity;
  masks.forEach((mask, id) => {
    const m = base.map(row => row.slice());
    format(m, id);
    coords.forEach(([x,y], i) => {
      const bit = (bytes[i >> 3] >> (7 - i % 8)) & 1; // Remainder bits are zero.
      m[y][x] = bit ^ Number(mask(x,y) === 0);
    });
    const score = penalty(m);
    if (score < min) { best = m; min = score; }
  });
  return best;
}

export function qrSvg(value) {
  const matrix = qrMatrix(value);
  const n = matrix.length + 8; // Four modules of quiet zone on each edge.
  let path = '';
  matrix.forEach((row, y) => {
    for (let x = 0; x < row.length;) {
      if (!row[x]) { x++; continue; }
      const start = x;
      while (row[x]) x++;
      path += `M${start+4} ${y+4}h${x-start}v1H${start+4}z`;
    }
  });
  return `<svg class="qr" role="img" aria-label="QR" viewBox="0 0 ${n} ${n}" shape-rendering="crispEdges">
    <rect width="100%" height="100%" fill="white"/><path fill="black" d="${path}"/></svg>`;
}

// The web listener serves only the control plane. GET /session returns
// {csrf,user:null} before login, then {csrf,user,spaces,admin?}. See README.
// Each write, including login, uses the token from the current session.
export async function request(path, {method = 'GET', csrf, body} = {}, send = fetch) {
  const headers = {'Accept': 'application/json', 'X-SC-Web': '1'};
  if (method !== 'GET') {
    if (typeof csrf !== 'string' || !csrf.trim()) throw new Error('Missing CSRF token');
    headers['X-CSRF-Token'] = csrf;
  }
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const response = await send('/api/web' + path, {
    method, headers, body: JSON.stringify(body), credentials: 'same-origin',
    mode: 'same-origin', redirect: 'error', cache: 'no-store', referrerPolicy: 'same-origin'
  });
  if (!response.ok) throw Object.assign(new Error('HTTP ' + response.status), {status: response.status});
  const text = await response.text();
  return text ? JSON.parse(text) : null;
}

function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, c =>
    ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'})[c]);
}

const MiB = 1024 * 1024;
function bytes(n) {
  const i = n > 0 ? Math.min(5, Math.floor(Math.log2(n) / 10)) : 0;
  return Number((n / 1024 ** i).toFixed(2)) + ' ' + ['B','KiB','MiB','GiB','TiB','PiB'][i];
}

function id(value) {
  if (!value || value === '.' || value === '..') throw new Error('Missing ID');
  return encodeURIComponent(value);
}

function activeSpace(state) {
  const spaces = state.session.spaces || [];
  return spaces.find(s => s.id === state.space) || spaces[0];
}

function requiredText(value) {
  const text = value?.trim();
  if (!text) throw new RangeError('Blank input');
  return text;
}

// Emit only the fields allowed for each operation. Never serialize the
// session, the device list or a whole form into a request.
export function mutation(state, op, fields = {}, target) {
  const {session} = state;
  const user = session.user;
  const put = (path, body) => ({method: 'PUT', path, body});
  const post = (path, body) => ({method: 'POST', path, body});
  const password = fields.password;
  const policy = prior => ({
    enabled: !!fields.enabled, max_items: Number(fields.max_items),
    retention_days: Number(fields.retention_days), trash_days: Number(fields.trash_days),
    protect_starred: !!fields.protect_starred, protect_pinned: !!fields.protect_pinned,
    policy_rev: prior.policy_rev
  });
  if (op === 'login' && !user) return post('/login', {username: requiredText(fields.username), password});
  if (!user) throw new Error('Sign in required');
  if (op === 'logout') return post('/logout');
  if (op === 'password') return put('/password', {current_password: fields.current_password, new_password: password});
  const space = activeSpace(state);
  if (space) {
    const base = '/spaces/' + id(space.id);
    if (op === 'invite') return post(base + '/invitations', {endpoint: requiredText(fields.endpoint)});
    if (op === 'revoke') return post(base + '/devices/' + id(target) + '/revoke');
    if (op === 'bridge' && space.mode === 'plain') return post(base + '/bridge-token');
    if (op === 'policy' && space.policy != null) return put(base + '/policy', policy(space.policy));
  }
  if (user.role !== 'admin') throw new Error('Admin required');
  const accounts = '/admin/accounts';
  function quota() {
    if (fields.quota === '') return null;
    const value = Math.round(Number(fields.quota) * MiB);
    if (!Number.isSafeInteger(value) || value < 0) throw new RangeError('Invalid quota');
    return value;
  }
  if (op === 'create') return post(accounts, {username: requiredText(fields.username), password, quota_bytes: quota()});
  if (op === 'defaults') return put('/admin/policy', policy(session.admin.policy));
  if (op === 'gc') return post('/admin/gc');
  if (op === 'rebuild') return post('/admin/rebuild-usage');
  const account = accounts + '/' + id(target);
  if (op === 'reset') return put(account + '/password', {new_password: password});
  if (op === 'delete') return {method: 'DELETE', path: account};
  if (op === 'quota') return {method: 'PATCH', path: account, body: {quota_bytes: quota()}};
  if (op === 'disable' || op === 'restore') {
    return {method: 'PATCH', path: account, body: {disabled: op === 'disable'}};
  }
  throw new Error('Unknown operation');
}

export const language = value => /^zh(?:-|$)/i.test(value) ? 'zh' : 'en';
const messages = lang => (cn, en) => lang === 'zh' ? cn : en;

function button(op, label, target = '', style = 'secondary') {
  return `<button type="button" class="${style}" data-op="${op}" data-id="${esc(target)}">${label}</button>`;
}

function meter(label, used, limit, t) {
  const capped = limit != null;
  const ratio = capped && limit > 0 ? Math.round(used / limit * 100) : used ? 100 : 0;
  const level = capped ? `<progress aria-label="${label}" class="${ratio >= 90 ? 'high' : ''}"
    value="${Math.min(100, ratio)}" max="100"></progress>` : '';
  return `<div class="meter"><div class="row"><strong>${label}</strong>
    <span class="numeric">${bytes(used)} / ${capped ? bytes(limit) : t('不限', 'Unlimited')}</span></div>${level}</div>`;
}

function retention(policy, op, t) {
  const number = (field, label, min = 1) => `<label>${label}<input required type="number" name="${field}"
    min="${min}" max="4294967295" step="1" value="${esc(policy[field])}"></label>`;
  const toggle = (field, label) => `<label class="check"><input name="${field}" type="checkbox"
    ${policy[field] ? 'checked' : ''}>${label}</label>`;
  return `<section><h2>${op === 'defaults' ? t('全局默认策略','Default retention') : t('历史保留策略','History retention')}</h2>
    <p>${op === 'defaults' ? t('用于新空间，已有空间保留自己的设置。','Applies to new spaces. Existing spaces keep their settings.') :
      t('启用后将自动清理超限或过期的记录。当前剪贴板始终保留。','Automatically remove excess or expired items. The current item is always kept.')}</p>
    <form data-op="${op}">
      ${toggle('enabled', t('启用自动清理','Enable automatic cleanup'))}
      <div class="fields">
        ${number('max_items', t('最多条数','Max items'))}
        ${number('retention_days', t('保留天数','Days to keep'))}
        ${number('trash_days', t('回收站天数','Days in trash'), 0)}
      </div>
      <div class="actions">
        ${toggle('protect_starred', t('保护星标','Keep starred'))}
        ${toggle('protect_pinned', t('保护置顶','Keep pinned'))}
      </div>
      <button>${t('保存策略','Save policy')}</button>
    </form></section>`;
}

const usernameInput = t => `<label>${t('用户名','Username')}<input name="username" autocomplete="username" required maxlength="128" autocapitalize="none" spellcheck="false"></label>`;
function passwordInput(t, current = false, login = false) {
  const label = login ? t('密码','Password') : current ? t('当前密码','Current password') : t('新密码','New password');
  return `<label>${label}<input type="password" name="${current && !login ? 'current_password' : 'password'}"
    required autocomplete="${current ? 'current' : 'new'}-password"></label>`;
}
function quotaInput(t, bytes) {
  return `<label>${t('配额（MiB）','Quota (MiB)')}<input name="quota" type="number" min="0" step="any"
    max="8589934591" value="${bytes == null ? '' : Number(bytes)/MiB}" placeholder="${t('不限','Unlimited')}"></label>`;
}

function devices(space, t) {
  const list = space.devices.map(device => `<li class="row">
    <div><strong>${esc(device.name || device.id)}</strong><small>${esc(device.id)}</small></div>
    ${device.revoked ? `<span class="badge">${t('已吊销','Revoked')}</span>` :
      button('revoke', t('吊销','Revoke'), device.id, 'danger')}</li>`).join('');
  return `<section><div class="row"><h2>${t('已配对设备','Paired devices')}</h2>
      <span class="badge">${space.devices.length}</span></div>
    ${list ? `<ul>${list}</ul>` : `<p>${t('尚无设备，可以先签发邀请。','No devices yet. Create an invitation to get started.')}</p>`}
    <hr>
    <h3>${t('添加设备','Add a device')}</h3>
    <form data-op="invite">
      <label>${t('同步地址（主机:端口）','Sync address (host:port)')}
        <input required name="endpoint" autocomplete="off" spellcheck="false" value="${esc(space.endpoint)}" placeholder="sync.example.org:8765"></label>
      <button>${t('签发一次性邀请','Create one-time invitation')}</button>
    </form>
    ${space.mode === 'plain' ? button('bridge', t('签发 iOS 快捷指令令牌','Issue iOS Bridge token')) :
      `<p>${t('加密空间不支持 iOS 桥接。新设备还需管理员批准。','Encrypted spaces do not support iOS Bridge. An admin must also approve new devices.')}</p>`}
  </section>`;
}

function personal(state, t) {
  const {user, spaces} = state.session;
  const space = activeSpace(state);
  return `<div class="row heading"><h1>${t('我的空间','My space')}</h1>
    ${space ? `<select aria-label="${t('选择空间','Select space')}" id="space">${spaces.map(s =>
      `<option value="${esc(s.id)}" ${s === space ? 'selected' : ''}>${esc(s.name || s.id)} · ${s.mode === 'plain' ?
        t('标准','Standard') : t('加密','Encrypted')}</option>`).join('')}</select>` : ''}</div>
    <div class="grid"><div class="stack">
      <section>${meter(t('账号用量','Account storage'), user.used_bytes, user.quota_bytes, t)}</section>
      ${space?.policy != null ? retention(space.policy, 'policy', t) : ''}
      <section><h2>${t('修改密码','Change password')}</h2>
        <form data-op="password">${passwordInput(t, true)}${passwordInput(t)}
        <button>${t('更新密码','Update password')}</button></form>
      </section>
    </div>
    ${space ? devices(space, t) : `<section><h2>${t('未分配空间','No space assigned')}</h2></section>`}</div>`;
}

function accountRow(account, user, t) {
  const {id, username, disabled} = account;
  return `<li><details>
    <summary>${esc(username)} <span class="badge">${disabled ? t('已禁用','Disabled') :
      account.role === 'admin' ? t('站长','Admin') : t('启用中','Active')}</span></summary>
    ${meter(t('用量','Usage'), account.used_bytes, account.quota_bytes, t)}
    <form class="inline" data-op="quota" data-id="${esc(id)}">
      ${quotaInput(t, account.quota_bytes)}<button>${t('修改配额','Set quota')}</button></form>
    ${user.id !== id ? `<form class="inline" data-op="reset" data-id="${esc(id)}">
      ${passwordInput(t)}<button class="secondary">${t('重置密码','Reset password')}</button></form>
      <div class="actions">${disabled ? button('restore', t('恢复账号','Restore'), id) :
        button('disable', t('禁用账号','Disable'), id)}
        ${button('delete', t('删除账号','Delete'), id, 'danger')}</div>` : ''}
    </details></li>`;
}

function administration({user, admin}, t) {
  return `<div class="row heading"><h1>${t('实例管理','Instance')}</h1></div>
    <div class="grid"><div class="stack">
      <section><h2>${t('服务器存储','Server storage')}</h2>
        ${meter(t('物理磁盘','Physical disk'), admin.disk_used_bytes, admin.disk_total_bytes, t)}
        ${meter(t('实例配额','Instance quota'), admin.used_bytes, admin.quota_bytes, t)}
        <div class="actions">${button('gc', t('立即回收空间','Run GC now'))}
          ${button('rebuild', t('重建用量对账','Rebuild usage'))}</div>
      </section>
      ${retention(admin.policy, 'defaults', t)}
    </div>
    <section><div class="row"><h2>${t('账号管理','Accounts')}</h2><span class="badge">${admin.accounts.length}</span></div>
      <details class="create"><summary>${t('新建账号','Add account')}</summary>
        <form data-op="create">${usernameInput(t)}${passwordInput(t)}${quotaInput(t)}
          <button>${t('创建账号','Create account')}</button></form>
      </details>
      <ul>${admin.accounts.map(account => accountRow(account, user, t)).join('')}</ul>
    </section></div>`;
}

export function render(state, lang = 'en') {
  const t = messages(lang);
  const {session} = state;
  if (!session) return button('refresh', t('重试','Try again'));
  const user = session.user;
  if (!user) return `<section class="login"><h1>${t('登录控制台','Sign in')}</h1>
    <p>${t('管理设备、邀请和存储空间。','Manage devices, invitations and storage.')}</p>
    <form data-op="login">${usernameInput(t)}${passwordInput(t, true, true)}
      <button>${t('登录','Sign in')}</button></form></section>`;
  const admin = user.role === 'admin';
  const showAdmin = admin && state.page === 'admin';
  return `<nav><span class="identity">${esc(user.username)}</span>
    ${admin ? button('personal', t('个人','Personal'), '', showAdmin ? 'tab' : 'tab current') +
      button('admin', t('站长','Admin'), '', showAdmin ? 'tab current' : 'tab') : ''}
    </nav>` + (showAdmin ? administration(session, t) : personal(state, t));
}

function promptFor(op, t) {
  return {
    delete: t('永久删除这个账号及其数据？此操作无法撤销。', 'Permanently delete this account and its data? This cannot be undone.'),
    disable: t('禁用这个账号？', 'Disable this account?'),
    revoke: t('吊销这台设备？重新连接需要再次配对。', 'Revoke this device? It will need to pair again.'),
    reset: t('重置此账号的密码？', 'Reset this account’s password?'),
    gc: t('立即清理不再引用的存储对象？', 'Collect unreferenced storage objects now?')
  }[op];
}

function errorMessage(error, op, t) {
  if (error.status === 401) return op === 'login' ? t('用户名或密码有误。','Incorrect username or password.') :
    t('请重新登录。','Please sign in again.');
  if (error.status === 403) return t('权限不足或会话已过期，请刷新后重试。','Access denied or session expired. Refresh and try again.');
  if (error.status === 409 && op === 'revoke') return t('请在加密空间的管理员设备上吊销并轮换密钥。','Revoke and rotate keys on the encrypted space’s admin device.');
  if (error.status === 409) return t('数据发生冲突，请刷新后检查。','Conflict. Refresh and check the current values.');
  if (error.status === 429) return t('请求过于频繁，请稍后再试。','Too many requests. Please try again later.');
  if (error.status) return t('请求失败','Request failed') + ' (HTTP ' + error.status + ')';
  if (error.message === 'Blank input') return t('必填项不能只包含空格。','Required fields cannot be blank.');
  if (error instanceof RangeError) return t('请检查输入范围。','Check the range of the entered values.');
  return t('无法确认操作结果，请检查连接并刷新。','Could not confirm the result. Check your connection and refresh.');
}

// A fast client clock can put a freshly issued invitation in the past.
export function revealDelay(result, now = Date.now()) {
  const ttl = Number(result?.ttl_ms);
  const delay = Number.isFinite(ttl) && ttl > 0 ? ttl : Number(result?.expires_at_ms) - now;
  return Number.isFinite(delay) && delay > 0 ? Math.min(2147483647, delay) : null;
}

function start() {
  const main = document.getElementById('main');
  const tools = document.getElementById('tools');
  const status = document.getElementById('status');
  const issued = document.getElementById('issued');
  const state = {session: null, page: 'personal', space: null};
  let busy = false, timer;
  let lang = language(navigator.language);
  let t = messages(lang);

  function draw() {
    document.documentElement.lang = lang;
    document.title = t('控制台','Console') + ' · SyncClipboard';
    tools.innerHTML = (state.session?.user ? button('refresh', t('刷新','Refresh')) +
      button('logout', t('注销','Sign out')) : '') + button('language', t('EN','中文'));
    main.innerHTML = render(state, lang);
  }

  function notify(message = '', failed = false) {
    status.className = failed ? 'error' : '';
    status.textContent = message;
  }

  function clearSecret() {
    clearTimeout(timer);
    issued.close();
    issued.replaceChildren();
  }

  function reveal(op, result) {
    clearTimeout(timer);
    const invite = op === 'invite';
    const value = invite ? result?.uri : result?.token;
    if (typeof value !== 'string' || !value || (invite && !value.startsWith('syncclip://pair?'))) {
      throw new Error('Invalid issuance response');
    }
    const title = invite ? t('一次性邀请','One-time invitation') : t('iOS 快捷指令令牌','iOS Bridge token');
    let qr = '';
    if (invite) {
      try {
        qr = qrSvg(value);
      } catch (e) {
        if (!(e instanceof RangeError)) throw e;
        qr = `<p>${t('地址过长，请手动输入下方邀请。','Too long for a QR code. Enter the invitation below manually.')}</p>`;
      }
    }
    const expires = Number(result.expires_at_ms);
    const expiry = Number.isFinite(expires) && expires > 0;
    const until = expiry ? new Date(expires).toLocaleString(lang) : '';
    issued.innerHTML = `<h2 id="issued-title">${title}</h2>${qr}
      <p>${t('仅显示一次。请勿公开或复制到同步剪贴板。','Shown once. Do not share or copy to a synced clipboard.')}</p>
      <code dir="ltr">${esc(value)}</code>
      ${expiry ? `<p>${t('过期时间','Expires')} ${esc(until)}</p>` : ''}
      ${button('dismiss', t('关闭','Close'))}`;
    issued.showModal();
    const delay = revealDelay(result);
    if (delay !== null) timer = setTimeout(clearSecret, delay);
  }

  async function reload() {
    const next = await request('/session');
    if (typeof next?.csrf !== 'string' || !next.csrf.trim()) throw new Error('Missing session token');
    if (next.user?.id !== state.session?.user?.id) {
      state.page = 'personal';
      state.space = null;
      clearSecret();
    }
    state.session = next;
    draw();
  }

  async function perform(op, target, form) {
    if (op === 'dismiss') return clearSecret();
    if (busy) return;
    notify();
    if (op === 'language') {
      lang = lang === 'zh' ? 'en' : 'zh';
      t = messages(lang);
      return draw();
    }
    if (op === 'admin' || op === 'personal') {
      state.page = op;
      return draw();
    }
    const prompt = promptFor(op, t);
    if (prompt && !window.confirm(prompt)) return;
    busy = main.inert = tools.inert = true;
    main.setAttribute('aria-busy', 'true');
    notify(t('处理中…','Working…'));
    let written = false;
    try {
      if (op !== 'refresh') {
        const fields = form ? Object.fromEntries(new FormData(form)) : {};
        const action = mutation(state, op, fields, target);
        if (form) for (const input of form.querySelectorAll('input[type=password]')) input.value = '';
        const result = await request(action.path, {...action, csrf: state.session.csrf});
        written = true;
        if (op === 'bridge' || op === 'invite') reveal(op, result);
        if (op === 'logout') {
          state.session = null;
          clearSecret();
          draw();
        }
      }
      await reload();
      notify(written ? t('操作成功。','Done.') : '');
    } catch (error) {
      if (error.status === 401 || !state.session || written) {
        state.session = null;
        draw();
        if (!written && error.status === 401 && op !== 'refresh') {
          try { await reload(); }
          catch (refreshError) { return notify(errorMessage(refreshError, 'refresh', t), true); }
        }
      }
      notify(written ? t('操作已提交，但结果加载失败。刷新后再检查。','Submitted, but the result could not be loaded. Refresh to check.') :
        errorMessage(error, op, t), true);
    } finally {
      busy = main.inert = tools.inert = false;
      main.setAttribute('aria-busy', 'false');
    }
  }

  document.addEventListener('click', event => {
    const el = event.target.closest('button[data-op]');
    if (el) perform(el.dataset.op, el.dataset.id);
  });
  main.addEventListener('submit', event => {
    event.preventDefault();
    const form = event.target;
    perform(form.dataset.op, form.dataset.id, form);
  });
  main.addEventListener('change', event => {
    if (event.target.id === 'space') {
      state.space = event.target.value;
      notify();
      draw();
    }
  });
  issued.addEventListener('cancel', clearSecret);
  window.addEventListener('pagehide', () => {
    clearSecret();
    state.session = null;
    main.replaceChildren();
    tools.replaceChildren();
  });
  window.addEventListener('pageshow', event => { if (event.persisted) perform('refresh'); });
  draw();
  const token = new URLSearchParams(location.hash.slice(1)).get('login');
  if (token) {
    history.replaceState(null, '', location.pathname);
    request('/session').then(({csrf}) => request('/login', {method: 'POST', csrf, body: {token}}))
      .then(() => perform('refresh'), async error => {
        await perform('refresh');
        notify(errorMessage(error, 'login', t), true);
      });
  } else perform('refresh');
}

if (typeof document !== 'undefined') start();
