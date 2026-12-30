// 并发条件上传验证，仅创建独立测试对象，不输出任何凭据。
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const base = 'http://127.0.0.1:8080';
async function main() {
  const credentials = JSON.parse(fs.readFileSync(path.join(__dirname, 'login.txt'), 'utf8'));
  const login = await fetch(`${base}/api/v1/auth/login`, {method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(credentials)});
  if (!login.ok) throw new Error(`登录失败 HTTP ${login.status}`);
  const token = (await login.json()).access_token;
  const auth = {authorization:`Bearer ${token}`};
  const prefix = `test_file/codex-put-${crypto.randomUUID()}`;
  console.log(`测试目录：${prefix}`);
  let passed = 0;
  for (let i=0;i<8;i++) {
    const url = new URL(`${base}/api/v1/files`);
    url.searchParams.set('directory',prefix);
    url.searchParams.set('filename',`${i}.txt`);
    const bodies = [`put-${i}-A`,`put-${i}-B`];
    const responses = await Promise.all(bodies.map(body=>fetch(url,{method:'POST',headers:{...auth,'content-type':'application/octet-stream'},body})));
    const statuses = responses.map(r=>r.status);
    const download = new URL(`${base}/api/v1/files/download`);
    download.searchParams.set('key',`${prefix}/${i}.txt`);
    const result = await fetch(download,{headers:auth});
    const content = await result.text();
    const winner = statuses.indexOf(201);
    const ok = winner >= 0 && statuses[1-winner] === 409 && result.status === 200 && content === bodies[winner];
    if (ok) passed++;
    console.log(`第 ${i+1} 轮：${ok?'通过':'异常'}；上传 HTTP ${statuses.join('/')}，下载 HTTP ${result.status}`);
    if (!ok) break;
  }
  console.log(`完成：${passed}/8 轮通过。`);
}
main().catch(e=>{console.error(`测试未完成：${e.message}`);process.exitCode=1;});
