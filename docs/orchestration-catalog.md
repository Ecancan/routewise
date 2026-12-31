# Orchestration model discovery and direct chat

Use an active Client or Shared key from **API Keys**, with explicit model access. Never use the server `routewise-token` file, even on loopback.

`GET /v1/models` and `POST /v1/chat/completions` require the Routewise client bearer, not a dashboard cookie; an anonymous `GET /v1/models` returns `401`. Supply `ROUTEWISE_API_KEY` through your existing secret environment. This example targets the default loopback address directly and passes the header via stdin, not process arguments (curl 7.55.0 or later):

```sh
curl --disable --fail --noproxy '*' --header @- http://127.0.0.1:8766/v1/models <<EOF
Authorization: Bearer ${ROUTEWISE_API_KEY:?Set the Routewise client bearer}
EOF
```

Model discovery is an OpenAI list response and is not cached by HTTP clients. The unfiltered list always includes `auto` (the legacy router alias) and may also list enabled `auto-*` profiles and eligible direct `provider/model` IDs. The `?provider=openrouter` filter excludes `auto` and all profiles. The effective capability matrix, provider readiness, and catalog policy determine which direct IDs are visible. Visibility is not a lasting entitlement. To run a direct request, copy an advertised `provider/model` ID verbatim into the chat body's `model`; only the first slash separates the provider from the upstream model ID. Direct requests use one selected transport/attempt and do not fall back. `auto` follows legacy automatic routing and can select another upstream.

See [Orchestration client setup](orchestration-clients.md) for bearer discovery, config sync, MCP examples and scoped requests.

- Discovery reads the effective Capability Matrix on every request. Unavailable, ambiguous, excluded, or unconfigured targets are not advertised or accepted. `orchestration.catalog.enabled: false` hides direct IDs and rejects direct requests, including cached IDs, without disabling `auto` or eligible named Auto profiles. Named profiles still require an eligible candidate in their active pool (or dynamic default) and honor the same allow/deny, readiness, pricing and capability filters in chat and Orchestration. `allow` and `deny` are exact ID arrays; deny wins. An omitted allowlist permits otherwise eligible seats, but explicitly metered API or custom targets also require an exact allow entry. `fallback_free_only` excludes metered direct routes and prevents a formerly free OpenRouter model from being used at nonzero prices. Paid OpenRouter additionally requires `premium_enabled`. Subscription identities cannot switch to API stand-ins.
- Filter with `?provider=openrouter`, `?input_modality=image`, or `?tools=true`. The list exposes model ID, owner, modalities, tool capability and a context limit when known. It does not expose endpoints, keys, prices, probe diagnostics, or routing rules. `refresh=1` rechecks the OpenRouter account catalog immediately; otherwise its successful account snapshot can be reused for up to 60 seconds. Matrix files and in-memory policy are re-read for each call. The existing background Matrix rebuild still follows its age policy for the default file.
- Direct chat uses one transport and one completion attempt. It does not classify, compact, pick an alternate model, or fall back after a provider error. OpenAI-compatible transports use native SSE; adapters with buffered results produce Chat SSE without rerunning the request. Both JSON and SSE use the requested ID; the inference ledger records the executing provider/model, with the original ID in `model_reason`. Client route overrides and orchestration metadata do not participate in direct authorization or get forwarded upstream.
- `orchestration.profiles` enables named routing profiles for discovery and execution. See [Orchestration control and inference](orchestration-control-api.md) for ranking and scoped authorization.
- Fast is expressed with model ids, but a client's per-request speed selector is honored: a chat request for `auto` that carries `service_tier: "priority" | "fast"` (OpenAI, Codex, Hermes) or Anthropic's `speed: "fast"` is routed through the enabled `auto-fast` profile, and the selector is consumed rather than forwarded upstream. When `auto-fast` is not enabled or the client's key is not allowed to use it, the request keeps ordinary `auto` routing.

Offline verification: `cargo test --offline --locked -- --test-threads=1`; `cargo build --offline --locked`; `ROUTEWISE_BIN="$PWD/target/debug/routewise" node --test tests/standalone_smoke.mjs`. The new HTTP fixtures use loopback mocks, not vendor accounts.
