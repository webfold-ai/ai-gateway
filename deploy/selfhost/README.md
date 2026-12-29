# Self-hosting Webfold AI Gateway

This is the real native Rust hub. It routes your configured model requests and records usage where your selected pipeline supports it. It is not an inference engine; provider charges are yours. Do not use an upstream Traceloop image as if it were the Webfold gateway.

## Local

From the checked-out reviewed revision, with authorized dependency access, run:

```bash
cargo build --locked --release --bin hub
./target/release/hub --version
export API_KEY_SERVER_SECRET  # set privately using your own secret manager
./target/release/hub key-digest < /run/secrets/customer-key
# Put the resulting digest and explicit tenant + model allowlist in the YAML api_keys table.
bash deploy/selfhost/run.sh /run/hub/config.yaml
curl --fail http://127.0.0.1:3000/health
```

The digest helper reads an operator-supplied existing key, not a new key. It uses the exact historical runtime derivation (including the AppState seed prehash), not a superficially similar digest from older comments. No plaintext key is written to config. Files and environment must be owner-private. Use distinct random secrets for the seed and customer bearer. A missing server secret now gives no table-backed authorization; the independent platform bearer is not supported in this self-host launch script.

Start from `config-example.yaml`; configure only your actual providers/models/pipelines, turn off trace content, configure budget limits and a durable usage destination before allowing paid provider requests. Example table row:

```yaml
api_keys:
  - tenant_id: customer-a
    key_digest_hex: "<runtime digest>"
    allowed_models: ["your-configured-model"]
```

Call GET /api/v1/models with the configured bearer; POST /api/v1/chat/completions with a configured model. A 200 health probe is not an authenticated or provider test. `/api/v1/spend` only exists under the configured spend-ledger pipeline and is a usage projection, not a settled invoice. No provider request was executed in this review.

## Docker

Build the owner image using the existing root Dockerfile and its documented authorized dependency source contexts; record image digest and binary version. Do not bypass pinned source or build gates. Set `HUB_IMAGE` to the exact verified image digest and use an operator-owned local config and private environment file; ensure the state directory is writable by that image's nonroot user.

```bash
docker compose -f deploy/selfhost/compose.yaml config --quiet
docker compose -f deploy/selfhost/compose.yaml up -d
```

Copy the restricted config to `deploy/selfhost/config.yaml` before starting; keep it out of Git. The only host-mapped socket is loopback. Native image build and Compose runtime are not qualified here.

## Kubernetes

Use the existing Helm chart with the verified owner image, no upstream image substitution, one replica for any local usage journal, ClusterIP service, management disabled, existing Secret references, explicit provider/pipeline configuration, and nonroot/read-only security context. A network policy and private TLS ingress must restrict access; credentials stay in Secrets, not values checked into Git. Check rendered manifests with `helm template` before any apply. The existing chart has not been executed here; persistence of any configured usage journal must be validated independently before replica/restart changes.

## Optional Cloudflare Worker

The neighboring `../workers/selfhost` is a bounded transport to **your actual native hub**, not a WASM model/provider runtime. Configure a fixed HTTPS native origin; terminate TLS in your own fixed origin tunnel. Never publish native management, metrics or trusted-platform bearer. Copy example Wrangler configuration, set owner-native-v1 only after validating native bearer checks and origin restriction, then use your own Wrangler account. No service has been deployed.

```bash
cd deploy/workers/selfhost
node --test worker.test.mjs
# cp wrangler.example.jsonc wrangler.jsonc  # then edit privately
# npx wrangler dev --local
```

The edge only exposes exact /api/v1 model/chat/completion/embedding/spend routes; it refuses caller tenant/pipeline claims and never follows redirects or retries paid operations. The configured native pipeline names are default, completions and embeddings, and must match your configuration. It forwards an ordinary self-host bearer to the fixed owner origin only and returns actual native HTTP/SSE output. Provider credentials, usage truth and entitlement remain native. This is not the platform-issued API-key facade or shared-machine token path.

## Verification

Executed: exact source-sliced runtime key/digest table test linked with pinned Apeiron v0.2.0 e98d525 (1/1); Node Worker transport test (one group with 22 assertions, synthetic native response). Full locked hub compile, actual Workerd/native end-to-end, Docker/Kubernetes starts and paid dispatch were not executed. Source candidate, no release or deployment.
