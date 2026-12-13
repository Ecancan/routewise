# Custom APIs

Any endpoint that speaks the OpenAI Chat Completions API can be added from the dashboard
(**Routing → Custom APIs**): a gateway (OpenRouter, Together, Groq, DeepInfra…), a cloud
provider, or your own vLLM, LM Studio, llama.cpp or Ollama server. No code, config file or
restart is involved.

## Adding one

1. **Connection** — a name, the base URL (everything before `/chat/completions`, e.g.
   `https://api.groq.com/openai/v1`) and the API key if it needs one. Keyless local servers
   are fine.
2. **Fetch models** — Routewise calls `GET {base}/models` with that key. This proves the URL
   and key work, and lists what the endpoint serves. Tick the models Routewise may use.
3. **Benchmark slug** (per model, optional) — the OpenRouter model whose benchmark scores this
   model inherits in the capability matrix. Routewise suggests one when the name matches an
   OpenRouter model (`llama-3.3-70b-instruct` → `meta-llama/llama-3.3-70b-instruct`). Without a
   slug the model starts with a neutral, imputed score, and evolution adjusts it from real
   outcomes.
4. **Billing and share** — *Billed per token*: the cost comes from the prices you enter
   ($ per million input/output tokens), or else from the benchmark model's OpenRouter price.
   A price of 0, for example for a local server, means no quota cost. *Flat-rate plan*: the
   cost only steers which of the plan's models is used. **Pool share** is the fraction of
   daily traffic the API should carry. The other plans keep their proportions of the rest.
5. **Save** — Routewise checks the URL again and sends a one-line test request to the
   first selected model. This proves the key works, which a public model list does not.
   A rejected key or model blocks the save, while a 429 counts as a valid key. The provider
   is written to `routes.json` as
   `custom_providers` with id `custom-<name>`, added to `pool.subscriptions` and
   `pool.target_share`, and the capability matrix is rebuilt in the background. Rebuilding
   needs the OpenRouter key, because benchmarks and prices come from OpenRouter.

Editing works the same way. Leave the key empty to keep the saved one. **Remove** drops the
provider from the matrix, the pool, every route list and the credential store.

## What it takes part in

Once saved, a custom API is a regular pool member:

- **routing**: the pool ranks its models by quality × cost × share, like the built-in plans;
- **failover**: a failing call moves on to the next candidate, with a context handoff;
- **cooldown**: a 401/402/403/429 benches it until `Retry-After`, or 15 minutes by default;
- **evolution**: its outcomes are recorded under its provider id and model.

Because a custom gateway may serve any vendor's models, the "GPT only via Codex / Claude only
via Anthropic" rule does not apply to it. Custom APIs are not used as Jev decision backends.

## Storage and safety

- `routes.json` holds only non-secret settings. The key is kept in the credential store
  (`credentials.json`, mode 0600) under `custom.<id>`. No API returns it, and the
  dashboard only shows whether one is saved.
- Upstream error bodies are never shown or logged, because they can echo the key. The
  dashboard only shows `Name request failed (HTTP 401)`.
- Base URLs must be plain `http(s)://host[:port]/path`. Embedded credentials, query strings
  and redirects are refused.

## API

All calls require a signed-in dashboard session or the local bearer token.

| Call | Body | Result |
|---|---|---|
| `GET /api/custom-providers` | | providers (with `key_configured`, `in_pool`, `target_share`) and limits |
| `POST /api/custom-providers` | `{"action":"discover","base_url":…,"api_key"?:…,"id"?:…}` | the endpoint's models with suggested benchmark slugs |
| `POST /api/custom-providers` | `{"action":"save","provider":{id?,label,base_url,billing,enabled,models},"api_key"?:…,"target_share"?:0.1}` | saves, then rebuilds the matrix |
| `POST /api/custom-providers` | `{"action":"delete","id":…}` | removes, then rebuilds the matrix |

For `save`, leaving out `api_key` keeps the stored key, `""` removes it, and any other value
replaces it.
