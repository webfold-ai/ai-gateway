# POSTMORTEM 2026-08-30 — acquisition failure pattern + the webfold shortcut

Status: **CORPUS FINDING** — this doc is the recorded lesson. A finding that stays in a chat
log did not happen; this is where it lives.

## The pattern of failure (name it, never repeat it)

While building the tcofold needs-sweep (eBay AU listing index), three acquisition
classes were built and each stalled the same way:

| class built | what it is | observed result |
|---|---|---|
| hand-rolled `chrome_srp` (`google-chrome --dump-dom` per query) | MY chrome launch | Akamai `Checking your browser` wall after ~7 sequential launches; then even the first launch times out |
| `webfold scrape` CLI (deployed `/home/ctown/.local/bin/webfold` 36M) | shipped CLI, one-shot | eBay `SORRY Something went wrong` error page (176 bytes) |
| DuckDuckGo `--dork-sweep` (curl + `webfold::social`) | search-index enum | DDG HTML endpoint returns 0 results (rate-limited) |

Meanwhile the **opencode-connected webfold MCP server** (persistent `/home/ctown/.local/bin/webfold-mcp` 33.7M session) returned the SAME SRP page as **status 200, 77 item ids, 102 prices, 238 KB, zero challenge** — seconds earlier, on the same egress.

## Why — the actual law

- The fold corpus rule is "the primitive is already there; check the deployed binary, not the
  source." I checked the source crate (`find-primitive.sh`, `webfold/src/*`) and the deployed
  CLI — but **not the deployed MCP binary's persistent runtime state.**
- The difference is a **warm, persistent webfold-mcp session** (its fetch holds a warm cookie
  jar / stealth state across many calls). Cold one-shot spawns of the *same binary* get the
  same Akamai wall my own chrome got. The running MCP server keeps state; my per-query
  subprocess calls and my chrome launches reset it.
- So the rule is: **drive the persistent webfold-mcp for acquisition; do not re-build a
  browser or a fetch for it.**

## The corrected acquisition rule (what future sessions MUST do)

> For any bulk web acquisition in this workspace: spawn `/home/ctown/.local/bin/webfold-mcp`
> ONCE, keep the MCP session alive, and issue repeated `webfold_fetch_json` calls over that
> one session — reuse its warm cookie/stealth state. Do NOT:
>   - launch your own chrome/`--dump-dom` per query,
>   - spawn webfold-mcp cold per query (resets the warm state),
>   - fall back to search-index dorking before this path is exhausted.
> Only then, if the persistent session is walled too, treat Akamai as the located boundary.

## Bonus: push harder on a warm session

A persistent session should tolerate many pages. Volume levers (untested at postmortem time,
listed for the next run):
- `_ipg=240` (SRP max items per page; the current `srp_url` uses `_ipg=60` — a 4× cheaper
  volume route with no extra requests),
- `_pgn=2,3,…` pagination from a warm session,
- per-listing fields already in the SRP markdown that the parser drops: **image URL**
  (the `i.ebayimg` thumb in the anchor line), **purchase type** (Buy It Now / or Best Offer),
  **watchers**, seller feedback score+count — extend `Listing`/`Observation` to carry them.

## Owner / reopen

Reopen if a warm persistent webfold-mcp session still cannot pass Akamai — that is the real
boundary; everything before it is a re-implementation avoidance problem, not an Akamai one.