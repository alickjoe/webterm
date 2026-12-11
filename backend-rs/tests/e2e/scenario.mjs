// End-to-end scenario exercising every API endpoint against a live backend and
// a real OpenSSH server. Prints a normalised transcript (JSON) to stdout so the
// TypeScript and Rust backends can be diffed.
//
//   node scenario.mjs <baseUrl> full            -> differential transcript
//   node scenario.mjs <baseUrl> seed <tag>      -> create user/connection/history
//   node scenario.mjs <baseUrl> verify <tag>    -> check seeded data + SSH works
//
// Env: SSH_HOST, SSH_PORT, SSH_USER, SSH_PASS, SSH_KEY_FILE, SSH_HOME, STATE_DIR
import fs from 'node:fs';

const [, , BASE, MODE = 'full', TAG = 'mig'] = process.argv;
const SSH = {
  host: process.env.SSH_HOST || 'sshd',
  port: Number(process.env.SSH_PORT || 2222),
  user: process.env.SSH_USER || 'tester',
  pass: process.env.SSH_PASS || 'testpass',
  key: process.env.SSH_KEY_FILE ? fs.readFileSync(process.env.SSH_KEY_FILE, 'utf8') : undefined,
  home: process.env.SSH_HOME || '/config',
};
const STATE_DIR = process.env.STATE_DIR || '/tmp';

const transcript = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function normalise(v) {
  if (typeof v === 'string') {
    return v
      .replace(/eyJ[\w-]+\.[\w-]+\.[\w-]+/g, '<jwt>')
      .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, '<uuid>')
      .replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z/g, '<ts>');
  }
  if (Array.isArray(v)) return v.map(normalise);
  if (v && typeof v === 'object') {
    const o = {};
    for (const [k, val] of Object.entries(v)) {
      o[k] = /^(owner|group)$/.test(k) ? '<id>' : normalise(val);
    }
    return o;
  }
  return v;
}

async function call(name, method, path, { token, body, form, raw, headers = {} } = {}) {
  const h = { ...headers };
  if (token) h.authorization = `Bearer ${token}`;
  let payload;
  if (form) payload = form;
  else if (raw !== undefined) payload = raw;
  else if (body !== undefined) {
    h['content-type'] = 'application/json';
    payload = JSON.stringify(body);
  }
  const res = await fetch(BASE + path, { method, headers: h, body: payload });
  const text = await res.text();
  const ct = res.headers.get('content-type') || '';
  let parsed = text;
  if (ct.includes('json')) {
    try { parsed = JSON.parse(text); } catch { /* keep text */ }
  }
  const rec = {
    name,
    status: res.status,
    contentType: ct.replace(/\s+/g, '').toLowerCase(),
    body: normalise(parsed),
  };
  for (const k of ['content-disposition', 'access-control-allow-origin', 'access-control-allow-methods', 'x-frame-options', 'content-security-policy']) {
    const v = res.headers.get(k);
    if (v) rec[k] = v;
  }
  transcript.push(rec);
  return { status: res.status, json: parsed, text, headers: res.headers };
}

function check(name, ok, detail) {
  transcript.push({ name, ok: !!ok });
  if (!ok) console.error(`CHECK FAILED: ${name}`, detail ?? '');
}

/** Opens the SSE stream and collects decoded terminal output. */
async function openStream(sessionId, token) {
  const ctrl = new AbortController();
  const res = await fetch(`${BASE}/api/terminal/sessions/${sessionId}/stream?token=${token}`, { signal: ctrl.signal });
  const state = { status: res.status, ct: res.headers.get('content-type'), events: [], output: '', closed: false };
  (async () => {
    const reader = res.body.getReader();
    const dec = new TextDecoder();
    let buf = '';
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const block = buf.slice(0, i);
          buf = buf.slice(i + 2);
          const ev = /^event: (.*)$/m.exec(block)?.[1];
          const data = /^data: (.*)$/m.exec(block)?.[1];
          if (!ev) continue;
          state.events.push(ev);
          if (ev === 'output') state.output += Buffer.from(JSON.parse(data).output, 'base64').toString('utf8');
          if (ev === 'close' || ev === 'error') state.last = { ev, data };
        }
      }
    } catch { /* aborted */ }
    state.closed = true;
  })();
  state.abort = () => ctrl.abort();
  return state;
}

async function waitFor(fn, ms = 10000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (fn()) return true;
    await sleep(100);
  }
  return false;
}

const passwordConn = (name = 'pw') => ({ name, host: SSH.host, port: SSH.port, username: SSH.user, authType: 'password', password: SSH.pass });
const b64 = (s) => Buffer.from(s).toString('base64');

async function full() {
  // --- misc / middleware
  await call('health', 'GET', '/api/health');
  await call('404', 'GET', '/api/does-not-exist');
  await call('preflight', 'OPTIONS', '/api/auth/login', { headers: { origin: 'http://x', 'access-control-request-method': 'POST' } });
  await call('malformed json', 'POST', '/api/auth/login', { raw: '{bad', headers: { 'content-type': 'application/json' } });
  await call('urlencoded login', 'POST', '/api/auth/login', { raw: 'username=nobody&password=x', headers: { 'content-type': 'application/x-www-form-urlencoded' } });

  // --- auth
  await call('register empty', 'POST', '/api/auth/register', { body: {} });
  await call('register invalid', 'POST', '/api/auth/register', { body: { username: 'a!', email: 'nope', password: '1' } });
  await call('register wrong types', 'POST', '/api/auth/register', { body: { username: 5, email: null, password: ['x'] } });
  await call('register', 'POST', '/api/auth/register', { body: { username: 'alice', email: 'alice@example.com', password: 'secret123' } });
  await call('register dup user', 'POST', '/api/auth/register', { body: { username: 'alice', email: 'a2@example.com', password: 'secret123' } });
  await call('register dup email', 'POST', '/api/auth/register', { body: { username: 'alice2', email: 'alice@example.com', password: 'secret123' } });
  await call('register bob', 'POST', '/api/auth/register', { body: { username: 'bob', email: 'bob@example.com', password: 'secret123' } });
  await call('login missing', 'POST', '/api/auth/login', { body: { username: 'alice' } });
  await call('login wrong', 'POST', '/api/auth/login', { body: { username: 'alice', password: 'nope' } });
  const { json: login } = await call('login', 'POST', '/api/auth/login', { body: { username: 'alice', password: 'secret123' } });
  const t = login.token;
  const { json: bobLogin } = await call('login bob', 'POST', '/api/auth/login', { body: { username: 'bob', password: 'secret123' } });
  const tb = bobLogin.token;
  await call('me no token', 'GET', '/api/auth/me');
  await call('me bad token', 'GET', '/api/auth/me', { token: 'x.y.z' });
  await call('me', 'GET', '/api/auth/me', { token: t });
  await call('me query token', 'GET', `/api/auth/me?token=${t}`);
  await call('auth-mounted 404', 'GET', '/api/connections/a/b/c', { token: t });
  await call('auth-mounted 401', 'GET', '/api/sftp/whatever');

  // --- connections
  await call('conn create invalid', 'POST', '/api/connections', { token: t, body: { name: '', port: 70000, authType: 'x' } });
  const { json: c1 } = await call('conn create pw', 'POST', '/api/connections', { token: t, body: passwordConn() });
  const { json: cBad } = await call('conn create wrong pw', 'POST', '/api/connections', { token: t, body: { ...passwordConn('bad'), password: 'wrong' } });
  const { json: cHost } = await call('conn create bad host', 'POST', '/api/connections', { token: t, body: { ...passwordConn('nohost'), host: 'no-such-host.invalid' } });
  const { json: cRefused } = await call('conn create refused', 'POST', '/api/connections', { token: t, body: { ...passwordConn('refused'), port: 1 } });
  let cKey;
  if (SSH.key) {
    ({ json: cKey } = await call('conn create key', 'POST', '/api/connections', { token: t, body: { name: 'key', host: SSH.host, port: SSH.port, username: SSH.user, authType: 'privateKey', privateKey: SSH.key } }));
  }
  const { json: list } = await call('conn list', 'GET', '/api/connections', { token: t });
  check('conn list count', Array.isArray(list) && list.length === (SSH.key ? 5 : 4));
  // listing order follows random UUID keys; compare as a set
  transcript[transcript.length - 2].body = [...transcript[transcript.length - 2].body].sort((a, b) => a.name.localeCompare(b.name));
  await call('conn list bob', 'GET', '/api/connections', { token: tb });
  await call('conn get', 'GET', `/api/connections/${c1.id}`, { token: t });
  await call('conn get other user', 'GET', `/api/connections/${c1.id}`, { token: tb });
  await call('conn update invalid', 'PUT', `/api/connections/${c1.id}`, { token: t, body: { port: 22 } });
  await call('conn update', 'PUT', `/api/connections/${c1.id}`, { token: t, body: { ...passwordConn('pw-renamed'), password: undefined } });
  await call('conn update 404', 'PUT', '/api/connections/00000000-0000-4000-8000-000000000000', { token: t, body: passwordConn() });
  await call('conn test pw', 'POST', `/api/connections/${c1.id}/test`, { token: t });
  await call('conn test wrong pw', 'POST', `/api/connections/${cBad.id}/test`, { token: t });
  await call('conn test refused', 'POST', `/api/connections/${cRefused.id}/test`, { token: t });
  const hostRes = await call('conn test bad host', 'POST', `/api/connections/${cHost.id}/test`, { token: t });
  // DNS error text depends on the resolver; compare only the shape.
  transcript[transcript.length - 1].body = { success: hostRes.json.success, message: '<dns error>' };
  check('bad host message', /ENOTFOUND|EAI_AGAIN/.test(hostRes.json.message), hostRes.json);
  if (cKey) await call('conn test key', 'POST', `/api/connections/${cKey.id}/test`, { token: t });
  await call('conn test 404', 'POST', '/api/connections/nope/test', { token: t });

  // --- history
  await call('history empty', 'GET', '/api/history', { token: t });
  for (const c of ['ls', 'pwd', 'ls', 'whoami']) await call(`history add ${c}`, 'POST', '/api/history', { token: t, body: { command: c } });
  await call('history add invalid', 'POST', '/api/history', { token: t, body: { command: '' } });
  await call('history list', 'GET', '/api/history', { token: t });
  await call('history bob', 'GET', '/api/history', { token: tb });
  await call('history clear', 'DELETE', '/api/history', { token: t });
  await call('history after clear', 'GET', '/api/history', { token: t });

  // --- terminal
  await call('term create invalid', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: 'x' } });
  await call('term create 404', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: '00000000-0000-4000-8000-000000000000' } });
  await call('term create wrong pw', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: cBad.id } });
  const { json: s1 } = await call('term create', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: c1.id } });
  const sid = s1.sessionId;
  const { json: sessions } = await call('term list', 'GET', '/api/terminal/sessions', { token: t });
  check('term list has session', sessions.length === 1 && sessions[0].connectionId === c1.id);
  await call('term list bob', 'GET', '/api/terminal/sessions', { token: tb });
  await call('term stream 404', 'GET', `/api/terminal/sessions/nope/stream?token=${t}`);
  await call('term stream other user', 'GET', `/api/terminal/sessions/${sid}/stream?token=${tb}`);
  await call('term stream no auth', 'GET', `/api/terminal/sessions/${sid}/stream`);

  const st = await openStream(sid, t);
  check('sse status', st.status === 200 && st.ct === 'text/event-stream', st);
  check('sse connected', await waitFor(() => st.events.includes('connected')));
  await call('term input', 'POST', `/api/terminal/sessions/${sid}/input`, { token: t, body: { data: b64('echo MARK_$((40+2))\n') } });
  check('sse echo output', await waitFor(() => st.output.includes('MARK_42')), st.output.slice(-500));
  await call('term input invalid', 'POST', `/api/terminal/sessions/${sid}/input`, { token: t, body: { data: 1 } });
  await call('term input 404', 'POST', '/api/terminal/sessions/nope/input', { token: t, body: { data: b64('x') } });
  await call('term input other user', 'POST', `/api/terminal/sessions/${sid}/input`, { token: tb, body: { data: b64('x') } });
  await call('term resize', 'POST', `/api/terminal/sessions/${sid}/resize`, { token: t, body: { cols: 132, rows: 43 } });
  await call('term resize invalid', 'POST', `/api/terminal/sessions/${sid}/resize`, { token: t, body: { cols: 0, rows: 1.5 } });
  await call('term input stty', 'POST', `/api/terminal/sessions/${sid}/input`, { token: t, body: { data: b64('stty size\n') } });
  check('pty resized', await waitFor(() => st.output.includes('43 132')), st.output.slice(-300));

  // remote exit -> stream closes
  const { json: s2 } = await call('term create 2', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: c1.id } });
  const st2 = await openStream(s2.sessionId, t);
  await waitFor(() => st2.events.includes('connected'));
  await call('term input exit', 'POST', `/api/terminal/sessions/${s2.sessionId}/input`, { token: t, body: { data: b64('exit\n') } });
  check('remote exit closes stream', await waitFor(() => st2.closed));
  transcript.push({ name: 'remote exit last event', last: st2.last });
  await sleep(300);
  await call('term list after exit', 'GET', '/api/terminal/sessions', { token: t });

  // session limit (MAX_SESSIONS_PER_USER=2 in e2e)
  const { json: s3 } = await call('term create 3', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: c1.id } });
  await call('term create over limit', 'POST', '/api/terminal/sessions', { token: t, body: { connectionId: c1.id } });

  await call('term close other user', 'DELETE', `/api/terminal/sessions/${sid}`, { token: tb });
  await call('term close', 'DELETE', `/api/terminal/sessions/${sid}`, { token: t });
  check('close ends stream', await waitFor(() => st.closed));
  transcript.push({ name: 'user close last event', last: st.last });
  await call('term close again', 'DELETE', `/api/terminal/sessions/${sid}`, { token: t });
  await call('term close 3', 'DELETE', `/api/terminal/sessions/${s3.sessionId}`, { token: t });

  // --- sftp
  await call('sftp create invalid', 'POST', '/api/sftp/sessions', { token: t, body: {} });
  await call('sftp create 404', 'POST', '/api/sftp/sessions', { token: t, body: { connectionId: '00000000-0000-4000-8000-000000000000' } });
  const { json: f1 } = await call('sftp create', 'POST', '/api/sftp/sessions', { token: t, body: { connectionId: cKey ? cKey.id : c1.id } });
  const S = `/api/sftp/sessions/${f1.sessionId}`;
  const dir = `${SSH.home}/e2e`;
  const q = (p) => encodeURIComponent(p);
  await call('sftp 404 session', 'GET', `/api/sftp/sessions/nope/list?path=/`, { token: t });
  await call('sftp other user', 'GET', `${S}/list?path=${q(SSH.home)}`, { token: tb });
  await call('sftp mkdir invalid', 'POST', `${S}/mkdir`, { token: t, body: {} });
  await call('sftp mkdir', 'POST', `${S}/mkdir`, { token: t, body: { path: dir } });
  await call('sftp mkdir exists', 'POST', `${S}/mkdir`, { token: t, body: { path: dir } });
  await call('sftp mkdir sub', 'POST', `${S}/mkdir`, { token: t, body: { path: `${dir}/Sub` } });
  await call('sftp write', 'PUT', `${S}/file/content`, { token: t, body: { path: `${dir}/a.txt`, content: 'hello 世界\n' } });
  await call('sftp write invalid', 'PUT', `${S}/file/content`, { token: t, body: { path: '' } });
  await call('sftp read', 'GET', `${S}/file/content?path=${q(`${dir}/a.txt`)}`, { token: t });
  await call('sftp read dir', 'GET', `${S}/file/content?path=${q(dir)}`, { token: t });
  await call('sftp read missing', 'GET', `${S}/file/content?path=${q(`${dir}/missing`)}`, { token: t });
  await call('sftp read no path', 'GET', `${S}/file/content`, { token: t });

  const fd = new FormData();
  fd.append('path', `${dir}/`);
  fd.append('file', new Blob([new Uint8Array([0, 1, 2, 3, 255, 0, 10])]), 'bin.dat');
  await call('sftp upload to dir', 'POST', `${S}/upload`, { token: t, form: fd });
  const fd2 = new FormData();
  fd2.append('path', `${dir}/b.txt`);
  fd2.append('file', new Blob(['B content']), 'ignored.txt');
  await call('sftp upload explicit', 'POST', `${S}/upload`, { token: t, form: fd2 });
  const fd3 = new FormData();
  fd3.append('path', `${dir}/`);
  await call('sftp upload no file', 'POST', `${S}/upload`, { token: t, form: fd3 });
  await call('sftp read binary', 'GET', `${S}/file/content?path=${q(`${dir}/bin.dat`)}`, { token: t });

  const fd4 = new FormData();
  fd4.append('path', `${dir}/big.txt`);
  fd4.append('file', new Blob(['x'.repeat(1024 * 1024 + 1)]), 'big.txt');
  await call('sftp upload big', 'POST', `${S}/upload`, { token: t, form: fd4 });
  await call('sftp read too large', 'GET', `${S}/file/content?path=${q(`${dir}/big.txt`)}`, { token: t });

  const dl = await fetch(`${BASE}${S}/download?path=${q(`${dir}/bin.dat`)}`, { headers: { authorization: `Bearer ${t}` } });
  const dlBuf = Buffer.from(await dl.arrayBuffer());
  transcript.push({ name: 'sftp download', status: dl.status, cd: dl.headers.get('content-disposition'), ct: dl.headers.get('content-type'), bytes: [...dlBuf] });
  await call('sftp download no path', 'GET', `${S}/download`, { token: t });

  await call('sftp rename', 'POST', `${S}/rename`, { token: t, body: { oldPath: `${dir}/b.txt`, newPath: `${dir}/c.txt` } });
  await call('sftp rename missing', 'POST', `${S}/rename`, { token: t, body: { oldPath: `${dir}/b.txt`, newPath: `${dir}/d.txt` } });
  await call('sftp rename invalid', 'POST', `${S}/rename`, { token: t, body: { oldPath: 'x' } });
  await call('sftp stat file', 'GET', `${S}/stat?path=${q(`${dir}/c.txt`)}`, { token: t });
  await call('sftp stat dir', 'GET', `${S}/stat?path=${q(dir)}`, { token: t });
  await call('sftp stat missing', 'GET', `${S}/stat?path=${q(`${dir}/zzz`)}`, { token: t });
  await call('sftp stat no path', 'GET', `${S}/stat`, { token: t });
  await call('sftp list', 'GET', `${S}/list?path=${q(dir)}`, { token: t });
  await call('sftp list missing', 'GET', `${S}/list?path=${q(`${dir}/zzz`)}`, { token: t });

  for (const p of ['a.txt', 'c.txt', 'bin.dat', 'big.txt', 'Sub']) {
    await call(`sftp delete ${p}`, 'DELETE', `${S}/file`, { token: t, body: { path: `${dir}/${p}` } });
  }
  await call('sftp delete missing', 'DELETE', `${S}/file`, { token: t, body: { path: `${dir}/a.txt` } });
  await call('sftp delete invalid', 'DELETE', `${S}/file`, { token: t, body: {} });
  await call('sftp delete dir', 'DELETE', `${S}/file`, { token: t, body: { path: dir } });
  await call('sftp stat deleted dir', 'GET', `${S}/stat?path=${q(dir)}`, { token: t });
  await call('sftp close other user', 'DELETE', S, { token: tb });
  await call('sftp close', 'DELETE', S, { token: t });
  await call('sftp close again', 'DELETE', S, { token: t });

  // --- connection delete
  await call('conn delete other user', 'DELETE', `/api/connections/${c1.id}`, { token: tb });
  await call('conn delete', 'DELETE', `/api/connections/${c1.id}`, { token: t });
  await call('conn delete again', 'DELETE', `/api/connections/${c1.id}`, { token: t });
  st.abort();
  st2.abort();
}

async function seed() {
  await call('register', 'POST', '/api/auth/register', { body: { username: `u_${TAG}`, email: `${TAG}@example.com`, password: 'secret123' } });
  const { json } = await call('login', 'POST', '/api/auth/login', { body: { username: `u_${TAG}`, password: 'secret123' } });
  await call('conn', 'POST', '/api/connections', { token: json.token, body: passwordConn(`conn_${TAG}`) });
  await call('history', 'POST', '/api/history', { token: json.token, body: { command: `cmd_${TAG}` } });
  fs.writeFileSync(`${STATE_DIR}/token_${TAG}`, json.token);
}

async function verify() {
  const { json, status } = await call('login', 'POST', '/api/auth/login', { body: { username: `u_${TAG}`, password: 'secret123' } });
  check('login ok', status === 200);
  const t = json.token;
  const tokenFile = `${STATE_DIR}/token_${TAG}`;
  if (fs.existsSync(tokenFile)) {
    const old = fs.readFileSync(tokenFile, 'utf8');
    check('old token accepted', (await call('me old token', 'GET', '/api/auth/me', { token: old })).status === 200);
  }
  const { json: conns } = await call('conns', 'GET', '/api/connections', { token: t });
  const c = conns.find((x) => x.name === `conn_${TAG}`);
  check('connection present', c && c.hasPassword);
  const { json: hist } = await call('history', 'GET', '/api/history', { token: t });
  check('history present', hist.commands.includes(`cmd_${TAG}`));
  const { json: test } = await call('test (decrypts secret)', 'POST', `/api/connections/${c.id}/test`, { token: t });
  check('ssh with migrated secret', test.success === true, test);
}

try {
  if (MODE === 'full') await full();
  else if (MODE === 'seed') await seed();
  else await verify();
} catch (e) {
  console.error(e);
  transcript.push({ name: 'exception', error: String(e) });
}
process.stdout.write(JSON.stringify(transcript, null, 1) + '\n');
const failed = transcript.filter((r) => r.ok === false || r.name === 'exception');
process.exit(failed.length ? 1 : 0);
