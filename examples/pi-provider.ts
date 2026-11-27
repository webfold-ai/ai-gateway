/**
 * The gateway provider: pi's one way to a model.
 *
 * ai-gateway (webfold-ai/ai-gateway) is the model plane — it takes an OpenAI-shaped request and
 * routes it to whichever provider should answer. Registering it here means pi needs no vendor
 * dialect of its own: `packages/ai/src/dialect` and the 466-model `packages/catalog` stop being
 * load-bearing, because the model list and the API shape both come from the gateway.
 *
 * Everything is an environment variable so nothing is baked in:
 *   AI_GATEWAY_URL    default http://10.0.63.10:3111/api/v1
 *   AI_GATEWAY_TOKEN  the bearer (gateway's AI_GATEWAY_PLATFORM_TOKEN)
 *   AI_GATEWAY_TENANT default "twn" (sent as x-ptyktos-tenant; required in platform-token mode)
 *   AI_GATEWAY_MODELS comma-separated ids; default "minimax/minimax-m3"
 */
// Drop this in a runtime's extension directory (`~/.pi/agent/extensions/aigw/index.ts` for pi)
// and the runtime needs no vendor dialect of its own: one OpenAI-shaped endpoint, the model list
// from the gateway, the vendor routing behind it.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const URL_BASE = process.env.AI_GATEWAY_URL ?? "http://10.0.63.10:3111/api/v1";
const TOKEN = process.env.AI_GATEWAY_TOKEN ?? "local-dev-token";
const TENANT = process.env.AI_GATEWAY_TENANT ?? "twn";
const IDS = (process.env.AI_GATEWAY_MODELS ?? "minimax/minimax-m3")
	.split(",")
	.map((s) => s.trim())
	.filter(Boolean);

export default function (pi: ExtensionAPI) {
	pi.registerProvider("ai-gateway", {
		name: "ai-gateway",
		baseUrl: URL_BASE,
		apiKey: TOKEN,
		api: "openai-completions",
		headers: { "x-ptyktos-tenant": TENANT },
		models: IDS.map((id) => ({
			id,
			name: id,
			reasoning: false,
			input: ["text"] as ("text" | "image")[],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 1_000_000,
			// 8k, not 32k: the OpenRouter balance will not cover a larger output reservation
			// (a 32k request is refused with 402 before the completion starts).
			maxTokens: 8_000,
		})),
	});
}
