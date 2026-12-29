// A narrow native hub transport. This is not an inference engine or a billing authority.
// The owner configures a fixed HTTPS gateway origin and native hub verifies the bearer.
const ROUTES = new Map([
  ["GET /api/v1/models", "default"],
  ["GET /api/v1/spend", "default"],
  ["POST /api/v1/chat/completions", "default"],
  ["POST /api/v1/completions", "completions"],
  ["POST /api/v1/embeddings", "embeddings"],
]);
const MAX = 1024 * 1024;
const reply = (status, error) => Response.json({error}, {status, headers:{"cache-control":"no-store"}});
async function limitBody(req) {
  const len = req.headers.get("content-length");
  if (len !== null && (!/^\d+$/.test(len) || Number(len) > MAX)) throw Error("bound");
  if (!req.body) throw Error("missing");
  const reader = req.body.getReader(), parts = [];
  let size = 0;
  try {
    while (true) {
      const {done, value} = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX) { await reader.cancel(); throw Error("bound"); }
      parts.push(value);
    }
  } finally { reader.releaseLock(); }
  const body = new Uint8Array(size);
  let offset = 0;
  for (const part of parts) { body.set(part, offset); offset += part.byteLength; }
  try { const value = JSON.parse(new TextDecoder("utf-8", {fatal:true}).decode(body)); if (!value || typeof value !== "object" || Array.isArray(value)) throw Error(); }
  catch { throw Error("json"); }
  return body;
}
export default {
  async fetch(req, env) {
    if (env.HUB_PROXY_MODE !== "owner-native-v1") return reply(503,"not_configured");
    const url = new URL(req.url);
    const pipeline = ROUTES.get(req.method + " " + url.pathname);
    if (!pipeline || url.search) return reply(404,"route_not_supported");
    // Never forward a caller's tenant, pipeline or platform authority assertion.
    if (["x-webfold-tenant","x-ptyktos-tenant","x-traceloop-pipeline","cookie"].some(name=>req.headers.has(name))) return reply(400,"unsupported_identity_header");
    const auth = req.headers.get("authorization");
    if (!auth || !/^Bearer [\x21-\x2b\x2d-\x7e]{32,1024}$/.test(auth)) return reply(401,"invalid_bearer");
    let origin;
    try {
      origin = new URL(env.HUB_ORIGIN);
      if (origin.protocol !== "https:" || origin.username || origin.password || origin.pathname !== "/" || origin.search || origin.hash) throw Error();
    } catch { return reply(503,"not_configured"); }
    const headers = new Headers({authorization:auth, accept:req.headers.get("accept") || "application/json", "x-traceloop-pipeline": pipeline});
    let body;
    if (req.method === "POST") {
      if (!/^application\/json(?:\s*;\s*charset=utf-8)?$/i.test(req.headers.get("content-type") || "")) return reply(415,"content_type");
      try { body = await limitBody(req); } catch (e) { return reply(e.message === "bound" ? 413 : 400,"invalid_body"); }
      headers.set("content-type", "application/json");
    }
    let result;
    try { result = await fetch(new URL(url.pathname, origin), {method:req.method,headers,body,redirect:"manual"}); }
    catch { return reply(502,"native_gateway_unavailable"); }
    if (result.status >= 300 && result.status < 400) { await result.body?.cancel(); return reply(502,"native_gateway_redirect"); }
    // Pass the native response stream, including SSE, without inventing receipt or metering.
    const out = new Headers({"cache-control":"no-store"});
    for(const name of ["content-type","retry-after","x-genai-provider-name","x-request-id"]) {
      const value = result.headers.get(name); if(value) out.set(name,value);
    }
    return new Response(result.body,{status:result.status,headers:out});
  }
};
