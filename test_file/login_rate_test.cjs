// 仅使用随机不存在用户名测试限流；不会记录或输出真实密码与令牌。
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const base = process.env.TEST_BASE_URL || 'http://127.0.0.1:8080';
async function login(body, extraHeaders = {}) {
  return fetch(`${base}/api/v1/auth/login`, {method:'POST',headers:{'content-type':'application/json', ...extraHeaders},body:JSON.stringify(body)});
}
async function main() {
  const credentials = JSON.parse(fs.readFileSync(path.join(__dirname,'login.txt'),'utf8'));
  const initial = await login(credentials);
  if (initial.status !== 200) throw new Error(`管理员登录 HTTP ${initial.status}；可能已有来源限流，请等待后重试`);
  const {access_token} = await initial.json();
  const username = `codex_missing_${crypto.randomBytes(8).toString('hex')}`;
  const statuses = [];
  for (let i=0; i<6; i++) {
    // 转发头每次变化；后端应忽略这些未经验证的来源信息。
    const result = await login({username,password:'intentionally-wrong-password'}, {'x-forwarded-for': `203.0.113.${i + 1}`});
    statuses.push(result.status);
  }
  console.log(`随机测试用户的登录状态：${statuses.join('/')}`);
  if (statuses.slice(0,5).some(s=>s!==401) || statuses[5]!==429) throw new Error('未达到预期；来源可能已有请求或并发检查触发限流');
  const logs = await fetch(`${base}/api/v1/auth/login-logs?limit=100`, {headers:{authorization:`Bearer ${access_token}`}});
  if (!logs.ok) throw new Error(`查询登录审计 HTTP ${logs.status}`);
  const page = await logs.json();
  const matches = page.items.filter(item=>item.username===username);
  const failed = matches.filter(item=>item.outcome==='failed').length;
  const limited = page.items.filter(item=>item.outcome==='limited').length;
  if (failed!==5 || limited<1 || !page.items.some(item=>item.username===credentials.username && item.outcome==='success'))
    throw new Error(`登录审计不符合预期：测试用户失败 ${failed} 条，限流 ${limited} 条`);
  if (matches.some(item=>item.source_ip.startsWith('203.0.113.'))) throw new Error('审计错误采信了客户端转发头');
  console.log(`通过：5 次失败、1 次限流；验证管理员成功日志及忽略伪造转发头。`);
}
main().catch(error=>{console.error(`测试未完成：${error.message}`);process.exitCode=1});
