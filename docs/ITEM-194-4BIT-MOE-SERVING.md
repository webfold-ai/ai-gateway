# Item 194 — 4-bit MoE serving on the RTX 3060 (tiered SSD → RAM → VRAM)

Status: **the served route is specified and the substrate is measured; the model class
(Qwen3.6-35B-A3B / Qwen4-35B-A3B-M, a hybrid MoE) is NOT yet servable by our own stack.**
This note records what exists, what is measured, and exactly where the serving path stops.

Owner request (verbatim): *"using webtrainer / apeiron + ai-gateway on 10.0.63.10 across the ram +
ssd + cpu and 3060 in 4bit load across ssd + gpu and ram ; qwen-4-35b-a3b ... we should be able to
just run that shit quite fast."*

## 1. The architecture (owner, 2026-12-05)

    apeiron      the CORE: formats, quantisation (incl. NanoQuant), Vulkan/SPIR-V kernels, proofs
    webtrainer   the DISTRIBUTED INFERENCE AND TRAINING ENGINE on top of apeiron
                 (serving/peregrine = the served path; compute-catalog = the heterogeneous layer)
    ai-gateway   the serving SURFACE above webtrainer's served path

No sglang, no vLLM, no llama.cpp in the product path. llama.cpp appears only as a labelled
measurement reference.

## 2. The model id, resolved from the catalogue

The owner's string `qwen-4-35b-a3b` is the **Qwen4-35B-A3B-M** class (that exact name appears in
the upstream uzu benchmark-mapping commit `c8b1acda`, "Match Qwen4-35B-A3B-M benchmark mappings on
UD-IQ4_NL"). Our own catalogue carries no id for it, so the pinned artefact is:

| field | value |
|---|---|
| upstream repo | `Qwen/Qwen3.6-35B-A3B` (the same A3B class, public, not gated) |
| upstream revision | `345d467b117d1fd5eda9b879a5988de9ae5f47a7` |
| arch tag | `qwen3_5_moe` — hybrid (delta-net + attention) **and** MoE |
| 4-bit GGUF repo | `unsloth/Qwen3.6-35B-A3B-GGUF` |
| GGUF revision | `a483e9e6cbd595906af30beda3187c2663a1118c` |
| GGUF file | `Qwen3.6-35B-A3B-UD-Q4_K_M.gguf` (20.6 GB) — `Q4_K_M`, one of the types our own reader admits (`apeiron::format::quant`) |

The unsloth GGUF is the **measurement reference artefact**: its quant type (`Q4_K_M`) is in our
reader, but the *carrier* the plan of record is our own **NanoQuant** (1.00 b/w), which lives in the
open apeiron PR #44 (see §6). No "latest": the revision is pinned above and the per-file SHA-256 is
recorded in the receipt (`bench/` on the box, item 194).

## 3. What our stack has today, by surface (read from source, not from a snapshot)

| capability | where | state |
|---|---|---|
| 4-bit weight formats | `apeiron::format::quant` (`block_geom`) | F32/F16, Q8_0, Q5_0, Q2_K/Q3_K/**Q4_K**/Q6_K (256-weight super-blocks), Q1_0/Q2_0, TQ1_0/TQ2_0, PQ2_0/PTQ1_0; embedding lookup admits F16/Q8_0/Q5_0/Q4_K/Q6_K/Q2_K/Q3_K |
| exact dequantisation | `apeiron::format::quant` | every finite `f16` is an exact multiple of the Q32.32 unit; affine Q4_K combination is integer arithmetic with no rounding at load |
| MoE kernels (GPU) | `apeiron::src/gpu/nn/moe.rs` | `gemv_dp4a_moe` (reads `SEL[slot]`, folds one expert's chart), `moe_topk_module` (produces `SEL` **and** the mixture weights **on the device**), `silu_mul_q_slot_module` (SwiGLU between the two routed gemvs); the weighted combine is retired into the down-projection epilogue (`weighted = true`) |
| MoE op (CPU) | `apeiron::src/engine/ops/moe.rs` | the CPU-side MoE forward |
| delta-net (GPU) | `apeiron::src/gpu/nn/deltanet.rs` (+ `src/gpu/spirv/train/delta_scan.spv`) | the gated delta rule on the device |
| served MoE dialect | `webtrainer/serving/peregrine/src/serve/model/moe.rs` | MoE as a **dialect, not an architecture**: tensor-naming detection (`MoeNames::detect`), per-layer dense/MoE mix **by tensor presence**, `MoeScoring::Softmax` (Qwen3.5/3.6) vs `Sigmoid` (DeepSeek-V3, GLM-4.5, bias steers selection only), shared expert |
| heterogeneous layer | `webtrainer/compute-catalog/src/seed.rs` | priced provider rows (per-GPU-second / per-GPU-hour, serverless, cold start, idle tail) + hardware profiles `cpu | vulkan | cuda | rocm` |
| served HTTP surface | `webtrainer/serving/peregrine/src/serve/server.rs` | OpenAI-compatible: `GET /health`, `GET /v1/models`, `POST /v1/completions`, `POST /v1/chat/completions`, SSE streaming |
| gateway surface | this repo | `src/providers/{openai,anthropic,azure,bedrock,vertexai}` + `decider`; a local engine is registered as an OpenAI-compatible provider with `base_url` |

## 4. The two gaps, located exactly (not "our stack cannot do MoE")

**(a) The fused whole-model GPU decode context admits no routed experts.**
`apeiron::src/gpu/decode/upload.rs:38-48` refuses a checkpoint whose tensor list contains
`ffn_gate_exps.weight`, `ffn_gate_inp.weight` or `attn_q_norm.weight`:

```
GpuDecode: blk.0.ffn_gate_exps.weight (QK-norm / MoE) is not ported
```

The same surface's header (`src/gpu/decode/model.rs:9`) states the full restriction set: *dense
softmax attention only (no recurrent layers, MoE, QK-norm, attention gate, knot or compact pool),
the fused default path only, one `Carrier` for every projection, the embedding and the head on the
`dm` scale face, no `seed_kv` prefill bridge, no delta-net reset.*

**The kernels are not the gap** — `make_moe_gemv` is already ported
(`src/gpu/decode/layer.rs:69`, `GemvSpec::moe`). What the fused context does not yet do is:
upload the expert charts, evaluate the router per token **on the device**, and dispatch the routed
gemv inside the recorded command buffer. The CPU served path already does the equivalent for the
same model class (`webtrainer/serving/peregrine/src/serve/model/moe.rs`) and is the reference for the
scoring contract.

**(b) The hybrid (recurrent) layer is refused by the same admission function.**
`src/gpu/decode/upload.rs:33-36` refuses any non-softmax mixer
(`MixerKind` has only `Softmax` and `Affine`), while the delta-net device kernels exist
(`src/gpu/nn/deltanet.rs`).

**Evidence that this is the live blocker for our own model class**: the 4-bit MoE artefact on the
box, `LFM2.5-8B-A1B-Q4_K_M.gguf`
(sha256 `4923ec14f06b968b74d663e5949867d2d9c3bf13a20b8be1a9f9af39989b2bb0`, 5,155,564,768 B), carries
`ffn_gate_exps.weight`, `ffn_gate_inp.weight`, `ffn_up_exps.weight`, `ffn_down_exps.weight` and
`attn_q_norm.weight` — i.e. it trips the refusal list exactly.

Both admissions are **apeiron-core** changes and are handed to item 195 with the file and reason
(see §6). They are not made here.

## 5. Measured on the box (10.0.63.10, `nervous-system-twn`)

Substrate: AMD Ryzen 7 5700X, 8 CPUs, 72,760 MiB RAM (58,700 MiB available), 107 GiB free on `/`,
NVIDIA GeForce RTX 3060, **8192 MiB VRAM**, driver 580.196.07, Vulkan ICD enumerating
`deviceName = NVIDIA GeForce RTX 3060`, `driverName = NVIDIA`, `apiVersion 1.4.312`.
The protected LightOnOCR tenant on `127.0.0.1:30000` is untouched and still answers HTTP 200.

| layer | measurement |
|---|---|
| substrate (CPU engine, apeiron default branch, `engine_profile`) | Qwen2.5-0.5B Q8_0 (`sha256 ca59ca7f13d0e15a8cfa77bd17e65d24f6844b554a7b6c12e07a5f89ff76844e`): **prefill 160.16 tok/s**, **decode 64.46 tok/s** (64 greedy tokens, 15.56 ms/token), busy cores 7.72 / 7.90 |
| substrate (Vulkan/SPIR-V, apeiron `--features gpu`) | the device is enumerated and our own dispatch cells run on it: **62 dispatch cells, 7 timed runs each**, device-vs-wall means recorded per cell (e.g. `adam_update n=896` device mean 3.378 µs vs wall 57.914 µs; `attn_dq t=512` device mean 68.133 µs) |
| tier: SSD vs RAM | the 4-bit MoE artefact reads **2.19 GB/s from SSD** (cold, this file's page cache dropped with `posix_fadvise(DONTNEED)`, 2.357 s) and **16.62 GB/s from RAM** (warm, 0.310 s) — the SSD→RAM tier step is **7.6×** for the exact bytes we would place |
| tier: VRAM | the packed chart is uploaded per projection (`upload_rows` → `pack_proj_f32` → `up_u32`); the device cost of the projections is in the dispatch receipt above |
| read ceiling (harness) | 38.7 / 37.5 / 36.8 GB/s (1 GiB sum, best of 3, 8/16/32 threads) |

**Not measured, therefore not claimed**: any tok/s for the 35B-A3B class on any substrate. The
fused GPU decode context refuses it (§4), the CPU served path's MoE dialect needs an HF checkpoint
directory (not a GGUF), and the model class additionally needs the hybrid/delta-net admission.

## 6. Blockers, with owners

1. **apeiron PR #44** ("import changes", 213 commits, 1,854 files) carries GOAL.md, the NanoQuant
   line, the served Qwen3-8B pack and the OpenAI-compatible endpoint. It is **OPEN and CONFLICTING**
   (`mergeable: CONFLICTING`, base `webfold-ai/apeiron:main`, head `sanguinehost/apeiron:main`),
   owned by Lucas Rose-Winters (sanguinehost). We must not build on an unlanded import: the NanoQuant
   carrier and the served endpoint are therefore unavailable to this lane, and the measurements above
   use the landed default branch only.
2. **Core asks for item 195** (apeiron core writes are owned there):
   - `src/gpu/nn/pool.rs` — the ported file uses modelfold's `&mut Kb` closures while apeiron's DSL
     threads the builder **by value** (`FnOnce(Kb) -> Kb`, see `Kb::iff`'s doc in `src/gpu/nn/mod.rs`).
     **The `gpu` feature does not compile at `main`**: 19 `E0308` errors ("expected `Kb`, found `()`").
     The fix is mechanical — make each `iff`/`loop_u` closure take `|mut k|` and return `k` — and the
     patched file compiles: `cargo build --release --features gpu --example engine_profile` succeeds
     and `cargo clippy --release --features gpu --lib` is clean. **This blocks every Vulkan
     measurement** until it lands. Patch and receipts are attached to item 195.
   - `src/gpu/decode/upload.rs` — admit routed experts (expert upload + device-side router + routed
     gemv in the recorded command buffer) and the delta-net reset, for a softmax-routed,
     shared-expert, per-layer-mixed model (the Qwen3.5/3.6 contract, per
     `webtrainer/serving/peregrine/src/serve/model/moe.rs`).
3. **webtrainer's served GPU branch** — `serving/peregrine/src/serve/gpu.rs` records the primitives
   shared with the bench path but states the product blocker in its own words: *"serving exists only
   on the CPU one"*, and `[AC2-RULER]`: 15 s per 4k sample on a 135M model, *"a real 8B session is
   not runnable at all. That blocks AC-PRODUCT, which is the goal."* Wiring `DecodeState::Gpu` to
   apeiron's fused decode context is the served-path half and depends on (2).

## 7. The served route through this gateway

The gateway fronts webtrainer's served path as an OpenAI-compatible provider — no new provider
type, no new daemon:

```yaml
# config/item194-4bit-moe-gateway.yaml
providers:
  - key: local-apeiron
    type: openai
    api_key: ${LOCAL_APEIRON_API_KEY}
    base_url: "http://127.0.0.1:8080"      # webtrainer's served path (peregrine server.rs)

models:
  - key: qwen3.6-35b-a3b-q4km
    type: qwen3.6-35b-a3b-q4km            # the model_type the served path advertises
    provider: local-apeiron
```

`/v1/models` then lists the served model and the model-router pools it, exactly as for any other
provider (`src/ai_models/registry.rs` groups by `model_type`; `src/providers/registry.rs` resolves
the provider). Nothing in the gateway needs to know about MoE, quantisation or tiers — those are
the engine's business.

## 8. The deployment recipe (declarative, recreatable from the pinned inputs)

| input | pin |
|---|---|
| apeiron | `webfold-ai/apeiron` @ `1be86dd2afa0ab88266ff1709135b4fa4f8eccb9` (+ item 195's landed takes) |
| webtrainer | `webfold-ai/webtrainer` @ `fbc75c393b471727a8cd48cae297934bb2ee09ee` |
| ai-gateway | `webfold-ai/ai-gateway` @ `477580fa939950868b9cd9aea2da8d8cf3979507` |
| model | `unsloth/Qwen3.6-35B-A3B-GGUF` @ `a483e9e6cbd595906af30beda3187c2663a1118c`, file `Qwen3.6-35B-A3B-UD-Q4_K_M.gguf` (sha256 in the item-194 receipt) |
| substrate | Vulkan/SPIR-V on the RTX 3060 (`8192 MiB` VRAM), driver `580.196.07`; CPU fallback with 58.7 GiB RAM |

House stack: `crane` + `nix`/`devenv` with `webfold-ai/caretaker` as the reference implementation;
the deployment is a Galvanize playbook/saga recipe so the serving path is recreated from the pins
above alone. Build and run happen **on the box only** — no cargo, no downloads, no builds on the
workstation.

## 9. Boundaries honoured

No credential values read or copied. No new signer, store, platform, daemon, broker or guest.
No trust bypass. The protected LightOnOCR tenant was never killed, evicted or restarted, and the
host was not rebooted. `known_hosts` untouched. No other lane's scratch, worktree or container
touched; all work of this lane lives in `/opt/item194` (freed at the end) and in the two worktrees.
The box stayed above its disk floor (`df -Pm /` 107,048 MB free before, 103,504 MB free after the
model download began, still > 100 GiB).

## 10. What the uzu take-in changes here (and what it does not)

uzu (`trymirai/uzu`, MIT, "Copyright (c) 2025 Mirai Tech Inc.", HEAD
`c8b1acda666bf4fed15c3b0efe3e55d0fd3af074`) is taken as **structure**, following the Dynamo pattern
exactly (`webtrainer/serving/peregrine/crates/UPSTREAM.md`, `LICENSE.uzu` kept unchanged beside the
forks, SPDX headers kept on every copied file, a numbered "Changes from upstream" list):

- taken: the `encodable_block` abstraction (`mlp/moe.rs`, `weaver.rs`, `weaver_layer.rs`), the
  config algebra, and `crates/uzu-engine-macros/src` (the `#[kernel]` **variant DSL** — one kernel
  body expanding per specialisation, which is exactly the fusion problem our fused decode context
  has);
- **not taken**: `crates/legacy` (bindings/ABI), their apps and dependency chain, their Metal
  kernels and clang-ast codegen, Slang and their `.slang` kernels, the WebGPU/naga path — our
  substrate stays Vulkan/SPIR-V over apeiron's hand-built SPIR-V builders;
- **our own MoE work stays authoritative**: `apeiron::src/gpu/nn/moe.rs` (`gemv_dp4a_moe`,
  `moe_topk_module`, `silu_mul_q_slot_module`), `apeiron::src/engine/ops/moe.rs` and webtrainer's
  served MoE dialect. uzu's `MoeWeights`/`MoeRoutingMode` device-side types and the weaver's
  top-children/frontier selection are the structural candidates; the router-bias rule (the bias
  steers **selection** and must never enter the mixture weight) is ours and is a correctness
  requirement, not a pattern.

Three readings done on the box (uzu cloned there, not on the workstation): the weaver's
`top_children` / `frontier` selection is a **structured** expert selection over a frontier buffer,
not a plain top-k, so it maps onto a *structured*-expert model rather than onto the Qwen3.5/3.6
softmax top-k contract we serve; `GlobalBufferCpuGpu` is a CPU/GPU buffer duality in
`safetensors.rs`/`mlp/moe.rs`/`stream.rs`, which is the same SSD+RAM+VRAM residency question our
expert cache has to answer, not a ready-made tiering; and `backends/common/kernel/matmul/routing.rs`
carries the matmul scheduling our GEMM planning is compared against.

## References

- item 194 (this lane's task) — the measured receipts
- item 195 — the apeiron-core lane (PR #44 take-in, the core asks above)
- `webfold-research/evidence/fold-reconcile/` — the evidence base (`PLAN.md`, `qwen35-feasibility.md`,
  `moe-gather-opportunity.md`, `moe-expert-cache.md`, `gpu-bandwidth.md`)
- `webtrainer/serving/peregrine/crates/UPSTREAM.md` — the provenance table (Dynamo precedent)
