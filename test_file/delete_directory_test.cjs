// 仅删除本次测试创建的空目录标记；不输出账号、密码或令牌。
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const base = 'http://127.0.0.1:8080';
const root = `test_file/codex-delete-dir-${crypto.randomUUID()}`;
async function main() {
  const credentials = JSON.parse(fs.readFileSync(path.join(__dirname,'login.txt'),'utf8'));
  const login = await fetch(`${base}/api/v1/auth/login`, {method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(credentials)});
  if (!login.ok) throw new Error(`登录失败 HTTP ${login.status}`);
  const {access_token} = await login.json();
  const auth = {authorization:`Bearer ${access_token}`};
  async function directory(method, directory, confirm = true) {
    const body = method === 'DELETE' ? {directory, confirm} : {directory};
    const response = await fetch(`${base}/api/v1/directories`, {method,headers:{...auth,'content-type':'application/json'},body:JSON.stringify(body)});
    return {status:response.status, body:response.status === 204 ? null : await response.json().catch(()=>null)};
  }
  async function upload(directory) {
    const url = new URL(`${base}/api/v1/files`);
    url.searchParams.set('directory',directory); url.searchParams.set('filename','keep.txt');
    const response = await fetch(url,{method:'POST',headers:{...auth,'content-type':'application/octet-stream'},body:'keep me'});
    if (response.status !== 201) throw new Error(`上传测试文件失败 HTTP ${response.status}`);
  }
  async function fileExists(directory) {
    const url = new URL(`${base}/api/v1/files/download`); url.searchParams.set('key',`${directory}/keep.txt`);
    const response = await fetch(url,{headers:auth});
    return response.status === 200 && await response.text() === 'keep me';
  }
  async function expect(response, status, code, label) {
    if (response.status !== status || (code && response.body?.code !== code)) throw new Error(`${label}：HTTP ${response.status}，code ${response.body?.code || '-'}`);
  }
  console.log(`测试目录：${root}`);
  const empty = `${root}/empty`, nonempty = `${root}/nonempty`, parent = `${root}/parent`, child = `${parent}/child`;
  await expect(await directory('POST',empty),201,null,'创建空目录');
  await expect(await directory('DELETE',empty,false),400,'INVALID_FILE_REQUEST','未确认删除');
  await expect(await directory('DELETE',empty),204,null,'删除空目录');
  await expect(await directory('DELETE',empty),404,'DIRECTORY_NOT_FOUND','重复删除');
  await expect(await directory('POST',nonempty),201,null,'创建非空目录');
  await upload(nonempty);
  await expect(await directory('DELETE',nonempty),409,'DIRECTORY_NOT_EMPTY','拒绝删除含文件目录');
  if (!await fileExists(nonempty)) throw new Error('非空目录中的文件异常');
  await expect(await directory('POST',parent),201,null,'创建父目录');
  await expect(await directory('POST',child),201,null,'创建子目录');
  await expect(await directory('DELETE',parent),409,'DIRECTORY_NOT_EMPTY','拒绝删除含子目录的目录');
  const implied = `${root}/implied`;
  await upload(implied);
  await expect(await directory('DELETE',implied),409,'DIRECTORY_NOT_EMPTY','拒绝删除仅由文件形成的目录');
  if (!await fileExists(implied)) throw new Error('无标记目录中的文件异常');
  await expect(await directory('DELETE','/'),400,'INVALID_FILE_REQUEST','拒绝删除根目录');
  const logs = new URL(`${base}/api/v1/file-operation-logs`); logs.searchParams.set('operation','delete_dir'); logs.searchParams.set('limit','100');
  const response = await fetch(logs,{headers:auth}); const page = await response.json();
  if (!response.ok || !page.items?.some(x=>x.object_key===`${empty}/` && x.outcome==='success') || !page.items?.some(x=>x.object_key===`${nonempty}/` && x.outcome==='failed')) throw new Error('删除目录日志异常');
  console.log('通过：空目录删除、确认校验、重复删除、非空保护、无标记目录保护、子目录保护、根目录保护和日志。');
}
main().catch(error=>{console.error(`测试未完成：${error.message}`);process.exitCode=1;});
