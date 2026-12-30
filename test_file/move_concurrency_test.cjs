// 仅在独立测试对象上验证并发移动；不打印凭据或令牌。
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');
const base = 'http://127.0.0.1:8080';
const credentials = JSON.parse(fs.readFileSync(path.join(__dirname, 'login.txt'), 'utf8'));
const prefix = `test_file/codex-concurrency-${crypto.randomUUID()}`;

async function main() {
  const login = await fetch(`${base}/api/v1/auth/login`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(credentials),
  });
  if (!login.ok) throw new Error(`登录失败，HTTP ${login.status}`);
  const { access_token: token } = await login.json();
  if (!token) throw new Error('登录响应缺少令牌');
  const auth = { authorization: `Bearer ${token}` };
  async function upload(key, data) {
    const p = key.lastIndexOf('/');
    const url = new URL(`${base}/api/v1/files`);
    url.searchParams.set('directory', key.slice(0, p));
    url.searchParams.set('filename', key.slice(p + 1));
    const res = await fetch(url, { method: 'POST', headers: { ...auth, 'content-type': 'application/octet-stream' }, body: data });
    if (res.status !== 201) throw new Error(`准备测试对象失败，HTTP ${res.status}`);
  }
  async function move(source, dest) {
    const res = await fetch(`${base}/api/v1/files/move`, {
      method: 'POST', headers: { ...auth, 'content-type': 'application/json' },
      body: JSON.stringify({ source_key: source, destination_key: dest, confirm: true }),
    });
    return { status: res.status, body: res.status === 204 ? null : await res.json().catch(() => null) };
  }
  async function get(key) {
    const url = new URL(`${base}/api/v1/files/download`);
    url.searchParams.set('key', key);
    const res = await fetch(url, { headers: auth });
    return { status: res.status, body: res.ok ? await res.text() : null };
  }
  console.log(`测试目录：${prefix}`);
  let passed = 0;
  for (let i = 0; i < 8; i++) {
    const a = `${prefix}/${i}-a.txt`, b = `${prefix}/${i}-b.txt`, dest = `${prefix}/${i}-destination.txt`;
    const contentA = `round-${i}-source-A`, contentB = `round-${i}-source-B`;
    // 同一父目录的写入会互斥，测试准备阶段顺序上传。
    await upload(a, contentA);
    await upload(b, contentB);
    const results = await Promise.all([move(a, dest), move(b, dest)]);
    const [destination, sourceA, sourceB] = await Promise.all([get(dest), get(a), get(b)]);
    const winner = results.findIndex(r => r.status === 204);
    const loser = winner === 0 ? 1 : 0;
    const source = [sourceA, sourceB];
    const contents = [contentA, contentB];
    const ok = winner >= 0 && results[loser].status === 409 && destination.status === 200 &&
      destination.body === contents[winner] && source[winner].status === 404 &&
      source[loser].status === 200 && source[loser].body === contents[loser];
    if (ok) passed++;
    console.log(`第 ${i + 1} 轮：${ok ? '通过' : '异常'}；移动状态 ${results.map(r => r.status).join('/')}；目标/源A/源B HTTP ${[destination, sourceA, sourceB].map(r => r.status).join('/')}`);
    if (!ok) {
      console.log('响应错误码：' + results.map(r => r.body?.code || '-').join('/'));
      console.log('停止进一步测试，保留测试对象供检查。');
      break;
    }
  }
  console.log(`完成：${passed}/8 轮通过。`);
  if (passed !== 8) return;
  let sourcePassed = 0;
  for (let i = 0; i < 8; i++) {
    const source = `${prefix}/same-${i}-source.txt`;
    const targets = [`${prefix}/same-${i}-A.txt`, `${prefix}/same-${i}-B.txt`];
    const content = `same-source-${i}`;
    await upload(source, content);
    const results = await Promise.all(targets.map(target => move(source, target)));
    const [old, a, b] = await Promise.all([get(source), ...targets.map(get)]);
    const winner = results.findIndex(r => r.status === 204);
    const other = winner === 0 ? 1 : 0;
    const output = [a, b];
    const ok = winner >= 0 && [404, 409].includes(results[other].status) && old.status === 404 &&
      output[winner].status === 200 && output[winner].body === content && output[other].status === 404;
    if (ok) sourcePassed++;
    console.log(`同源第 ${i + 1} 轮：${ok ? '通过' : '异常'}；移动状态 ${results.map(r => r.status).join('/')}；源/目标A/目标B HTTP ${[old, a, b].map(r => r.status).join('/')}`);
    if (!ok) { console.log('停止进一步测试，保留测试对象供检查。'); break; }
  }
  console.log(`同源测试：${sourcePassed}/8 轮通过。`);
  if (sourcePassed !== 8) return;
  let crossPassed = 0;
  for (let i = 0; i < 8; i++) {
    const source = `${prefix}/cross-${i}-source.txt`, dest = `${prefix}/cross-${i}-target.txt`;
    const moving = `moving-${i}`, uploading = `uploading-${i}`;
    await upload(source, moving);
    const url = new URL(`${base}/api/v1/files`);
    url.searchParams.set('directory', prefix);
    url.searchParams.set('filename', `cross-${i}-target.txt`);
    const [moved, uploaded] = await Promise.all([
      move(source, dest),
      fetch(url, { method: 'POST', headers: { ...auth, 'content-type': 'application/octet-stream' }, body: uploading }),
    ]);
    const [old, target] = await Promise.all([get(source), get(dest)]);
    const moveWon = moved.status === 204 && uploaded.status === 409 && old.status === 404 && target.body === moving;
    const uploadWon = uploaded.status === 201 && moved.status === 409 && old.status === 200 && old.body === moving && target.body === uploading;
    const ok = target.status === 200 && (moveWon || uploadWon);
    if (ok) crossPassed++;
    console.log(`移动与上传第 ${i + 1} 轮：${ok ? '通过' : '异常'}；移动/上传 HTTP ${moved.status}/${uploaded.status}`);
    if (!ok) { console.log('停止进一步测试，保留测试对象供检查。'); break; }
  }
  console.log(`移动与上传测试：${crossPassed}/8 轮通过。`);
}
main().catch(error => { console.error(`测试未完成：${error.message}`); process.exitCode = 1; });
