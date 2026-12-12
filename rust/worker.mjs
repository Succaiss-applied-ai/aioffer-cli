// Rust 负责公开路由、鉴权和持久化。本进程仅在私有 Unix 套接字上复用上游协议。
import express from "express";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createApplicationGatewaySidecar } from "../dist/gateway/sidecar.js";
import { JsonAutoApplyBatchRepository } from "../dist/gateway/auto-apply-service.js";
import { VisionAgent } from "../dist/gateway/vision-agent.js";
import { requireReadyDevice, assertAutoApplyPluginVersion } from "../dist/gateway/device-registry.js";
import { matchSiteAdapter } from "../dist/gateway/site-adapter-registry.js";
import { candidateProfileSchema } from "../dist/gateway/application-contract.js";
import { providers, complete, validateEndpoint, modelConfigSchema } from "../dist/local/providers.js";
import { extractProfile } from "../dist/local/profile.js";
import { parseMineru } from "../dist/local/mineru.js";
import { testVisionModel } from "../dist/local/vision-probe.js";

process.umask(0o077);
const [dir,socket] = process.argv.slice(2);
const read = file => JSON.parse(readFileSync(join(dir,file+".json"),"utf8"));
const secrets = read("secrets");
const config = () => {
  try { return read("config") }
  catch (e) { if (e.code === "ENOENT") return {}; throw e }
};
const model = () => {
  const m = config().model;
  if (!m) throw Error("请先配置视觉模型");
  return m;
};
const owner = {tenantId:"local",userId:"local-user"};
const dataDir = join(dir,"gateway");
const gateway = createApplicationGatewaySidecar({
  dataDir, accessToken:secrets.apiToken, tenantId:owner.tenantId,
  autoApplySigningSecret:secrets.signingSecret,
  visionAgent:new VisionAgent({
    isConfigured:()=>Boolean(config().model),
    completion:input=>complete(model(),input)
  })
});
const repository = new JsonAutoApplyBatchRepository(join(dataDir,"auto-apply-batches.json"));
const actions = {
  providers:()=>providers,
  validate:input=>{
    validateEndpoint(input.baseUrl);
    return modelConfigSchema.parse(input);
  },
  probe:async()=>({ok:true,message:await testVisionModel(model())}),
  extract:async input=>{
    const m=model();
    const bytes=Buffer.from(input.data,"base64");
    const text=input.plain?bytes.toString("utf8"):await parseMineru(bytes,input.name,config().mineruKey??"");
    return {profile:await extractProfile(text,m),text};
  },
  profile:input=>candidateProfileSchema.parse(input),
  devices:()=>gateway.devices.list(owner.tenantId,owner.userId),
  bootstrap:async()=>{
    await gateway.autoApply.activateOwner(owner);
    const {bootstrapToken}=await gateway.pairings.createBootstrap({...owner,expiresInSeconds:120});
    return {bootstrapToken,gatewayBaseUrl:"http://127.0.0.1:19876/automation"};
  },
  ready:async input=>{
    const device=await requireReadyDevice(gateway.devices,owner.tenantId,owner.userId,input.id);
    assertAutoApplyPluginVersion(device);
    if (!device.capabilities.includes("aioffer.local-runtime.v1")) throw Error("请重新连接本项目扩展");
    return {ok:true};
  },
  support:input=>input.urls.map(url=>matchSiteAdapter(url)),
  find:input=>repository.findByIdempotencyKey(owner.tenantId,owner.userId,input.id),
  create:input=>gateway.autoApply.create({...input,...owner}),
  get:input=>gateway.autoApply.get(input.id,owner),
  run:input=>gateway.gateway.get(input.id),
  confirm:input=>gateway.autoApply.confirmLocalReview(input.batch,input.job,input.hash,owner)
};
const app=express();
app.disable("x-powered-by");
app.post("/rpc/:action",express.json({limit:"32mb"}),async(req,res)=>{
  if(req.get("authorization")!=="Bearer "+secrets.apiToken || !Object.hasOwn(actions,req.params.action))
    return res.sendStatus(403);
  res.json((await actions[req.params.action](req.body))??null);
});
app.use(gateway.app);
app.use((err,_req,res,_next)=>{
  res.status(409).json({message:err.name==="ZodError"?"输入格式错误，请核对字段":err.message});
});
const server=app.listen(socket,()=>console.log("ready"));
let stopping=false;
async function stop(){
  if (stopping) return;
  stopping=true;
  server.close();
  await gateway.runtime.stop();
  process.exit(0);
}
process.stdin.resume();
process.stdin.on("end",stop);
process.on("SIGTERM",stop);
process.on("SIGINT",()=>{}); // 由 Rust 等待在途请求并关闭 stdin
