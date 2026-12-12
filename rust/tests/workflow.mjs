// 使用独立目录、模拟模型和未连接浏览器的虚拟设备。不会认领命令或访问企业官网。
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { randomUUID } from "node:crypto";
import { mkdtemp, readFile, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const dir=await mkdtemp(join(tmpdir(),"aioffer-rust-test-"));
const origin="http://127.0.0.1:19876";
let token, child, calls=0;
const mock=createServer((req,res)=>{
  calls++;
  req.resume();
  const profile={schemaVersion:"candidate-profile.v1",basic:{fullName:"测试用户"},skills:["Rust"]};
  res.setHeader("content-type","application/json");
  res.end(JSON.stringify({choices:[{message:{content:JSON.stringify(profile)}}]}));
});
mock.listen(0,"127.0.0.1");
await once(mock,"listening");
async function launch(){
  child=spawn("./target/release/aioffer",["start","--no-open"],{
    env:{...process.env,AIOFFER_DATA_DIR:dir},stdio:["ignore","pipe","inherit"]
  });
  let ready=false;
  child.stdout.on("data",b=>{if(b.toString().includes("已启动"))ready=true});
  for(let n=0;n<1200&&!ready&&child.exitCode===null;n++)await sleep(100);
  assert.ok(ready,"本机服务启动失败");
  token=JSON.parse(await readFile(join(dir,"secrets.json"))).apiToken;
}
async function stop(){
  if(child && child.exitCode===null && child.signalCode===null){
    const done=once(child,"exit");
    child.kill("SIGTERM");
    await done;
  }
}
async function api(path,body,status=200,headers={}){
  const response=await fetch(origin+path,{
    method:body===undefined?"GET":"POST",
    headers:{authorization:"Bearer "+token,"content-type":"application/json",...headers},
    body:JSON.stringify(body),signal:AbortSignal.timeout(60000)
  });
  const data=await response.json();
  assert.equal(response.status,status,path+" "+(data.message??""));
  return data;
}
try {
  await launch();
  assert.equal((await api("/health")).jobs,29627);
  for(const p of ["/","/dist/app.css","/dist/antd.css","/dist/app.js"]){
    const r=await fetch(origin+p);
    assert.ok(r.ok && (await r.arrayBuffer()).byteLength>100);
  }
  await api("/api/status",undefined,401,{authorization:""});
  await api("/api/status",undefined,403,{origin:"https://example.org"});
  await api("/automation/auto-apply/v1/batches",{},403);
  await api("/rpc/create",{},404);
  console.log("静态资源、鉴权与路由保护通过");
  const model={provider:"compatible",baseUrl:"http://127.0.0.1:"+mock.address().port+"/v1",model:"test",apiKey:randomUUID()};
  await api("/api/config",{model});
  assert.ok(!JSON.stringify(await api("/api/status")).includes(model.apiKey));
  await api("/api/config",{model:{...model,baseUrl:"https://example.org",apiKey:""}},409);
  const file={name:"测试.md",data:Buffer.from("测试用户 Rust").toString("base64")};
  await api("/api/resumes/import",file,409);
  assert.equal(calls,0);
  const draft=await api("/api/resumes/import",{...file,allowExternalParsing:true},201);
  assert.equal(calls,1);
  assert.equal(draft.profile.skills[0].summary,"Rust");
  assert.equal(await (await fetch(draft.assets[0].fileRef)).text(),"测试用户 Rust");
  assert.equal((await fetch(draft.assets[0].fileRef+"a")).status,403);
  const resume=await api("/api/resumes/"+draft.id+"/confirm",{profile:draft.profile,confirmedByUser:true},201);
  assert.notEqual(resume.id,draft.id);
  console.log("本地模拟模型、简历解析授权、签名附件和版本确认通过");
  const {bootstrapToken}=await api("/api/bootstrap",{});
  const deviceId="synthetic-"+randomUUID();
  const device={bootstrapToken,deviceId,pluginInstalled:true,pluginVersion:"1.0.12",capabilities:["batch_auto_apply.v1","account_logout_fence.v1","aioffer.local-runtime.v1"]};
  await api("/automation/device-bridge/v1/bootstrap:exchange",device,201,{authorization:"",origin:"chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
  assert.equal((await api("/api/devices"))[0].deviceId,deviceId);
  const job=(await api("/api/jobs?capability=assisted")).items[0];
  const request={versionId:resume.id,deviceId,mode:"assisted",jobIds:[job.jobId]};
  await api("/api/preview",{...request,mode:"auto"},409);
  await api("/api/preview",{...request,versionId:draft.id},409);
  assert.equal((await api("/api/preview",request)).jobs[0].jobId,job.jobId);
  const input={...request,confirmedByUser:true,idempotencyKey:randomUUID()};
  const results=await Promise.all([api("/api/attempts",input,201),api("/api/attempts",input,201)]);
  const batchId=results[0].batchId;
  assert.ok(batchId && batchId===results[1].batchId);
  await api("/api/attempts",{...input,idempotencyKey:randomUUID()},409);
  await api("/api/attempts",{...input,allowConsentClick:true},409);
  const records=await api("/api/attempts");
  assert.equal(records.length,1);
  assert.equal(records[0].batch.confirmation.allowAutomaticFinalSubmit,false);
  assert.ok(!records[0].payload);
  await api("/automation/auto-apply/v1/batches/"+batchId+"/cancel",{});
  console.log("模拟设备配对、预览、并发防重和取消批次通过");
  await stop();
  const path=join(dir,"attempts.json");
  const attempts=JSON.parse(await readFile(path));
  delete attempts[0].batchId;
  attempts[0].state="creating";
  await writeFile(path,JSON.stringify(attempts));
  await launch();
  const history=await api("/api/attempts");
  assert.equal(history[0].batchId,batchId);
  assert.equal(history[0].batch.status,"cancelled");
  console.log("重启断点恢复通过");
} finally {
  await stop();
  mock.close();
  await rm(dir,{recursive:true,force:true});
}
