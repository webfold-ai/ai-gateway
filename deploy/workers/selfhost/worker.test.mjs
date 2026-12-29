import worker from "./worker.mjs";
import { test } from "node:test";
import assert from "node:assert/strict";
const env={HUB_PROXY_MODE:"owner-native-v1",HUB_ORIGIN:"https://native.invalid"};
const key="Bearer synthetic-fixture-key-01234567890123";
const actual=globalThis.fetch;
test("narrow route contract, native authority and response stream",async()=>{
  const calls=[];
  globalThis.fetch=async(url,opts)=>{ calls.push({url:String(url),opts});return new Response("data: x\n\n",{status:200,headers:{"content-type":"text/event-stream","set-cookie":"private=ignore"}}); };
  try {
    const send=(p,options={},settings=env)=>worker.fetch(new Request("https://edge.invalid"+p,{...options,headers:{authorization:key,...options.headers}}),settings);
    assert.equal((await send("/api/v1/models",{},{})).status,503);
    assert.equal((await send("/metrics")).status,404);
    assert.equal((await send("/api/v1/models?tenant=a")).status,404);
    assert.equal((await send("/api/v1/models",{headers:{authorization:"Bearer bad"}})).status,401);
    assert.equal((await send("/api/v1/models",{headers:{"x-webfold-tenant":"other"}})).status,400);
    assert.equal((await send("/api/v1/models",{headers:{"x-traceloop-pipeline":"other"}})).status,400);
    assert.equal((await send("/api/v1/models",{}, {...env,HUB_ORIGIN:"https://native.invalid/path"})).status,503);
    assert.equal((await send("/api/v1/chat/completions",{method:"POST",body:"{}"})).status,415);
    assert.equal((await send("/api/v1/chat/completions",{method:"POST",headers:{"content-type":"application/json"},body:"{"})).status,400);
    assert.equal((await send("/api/v1/chat/completions",{method:"POST",headers:{"content-type":"application/json"},body:JSON.stringify({prompt:"x".repeat(1048576)})})).status,413);
    assert.equal(calls.length,0);
    const r=await send("/api/v1/chat/completions",{method:"POST",headers:{"content-type":"application/json"},body:JSON.stringify({model:"local-model",messages:[{role:"user",content:"hello"}]})});
    assert.equal(r.status,200); assert.equal(await r.text(),"data: x\n\n"); assert.equal(r.headers.get("set-cookie"),null);
    assert.equal(calls[0].url,"https://native.invalid/api/v1/chat/completions"); assert.equal(calls[0].opts.headers.get("authorization"),key);
    assert.equal(calls[0].opts.headers.get("x-webfold-tenant"),null); assert.equal(calls[0].opts.redirect,"manual");
    assert.equal((await send("/api/v1/embeddings",{method:"POST",headers:{"content-type":"application/json"},body:'{"model":"embed","input":"hello"}'})).status,200);
    assert.equal(calls[1].opts.headers.get("x-traceloop-pipeline"),"embeddings");
    globalThis.fetch=async()=>new Response(null,{status:302,headers:{location:"https://elsewhere.invalid"}});
    assert.equal((await send("/api/v1/spend")).status,502);
    globalThis.fetch=async()=>new Response("native refused",{status:401});
    assert.equal((await send("/api/v1/models")).status,401);
  } finally {globalThis.fetch=actual;}
});
