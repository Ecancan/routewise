> Historical design note, written for the 0.3 Python service. The modules it names now live in `src/` (see the architecture guide) (for example `proxy.py` → `src/application/proxy.rs`); the offline importer is `routewise import-outcomes`.

Evolution v1 feasibility: Hermes turn to delivered answer
===========================================================

Baseline: `0c5c8b6`. This is read-only analytics investigation; nothing here
changes routing weights, budgets, model selection, or production config
semantics. Scope is explicitly step 1 of `docs/session-evolution-plan.md`.

What was inspected
------------------
- This machine's own Hermes agent source at `~/.hermes/hermes-agent`
  (`gateway/session_transcript.py`, `hermes_state_sessions.py`,
  `hermes_state_maintenance.py`, `gateway/session_route_identity.py`), read
  only for field names and storage shape -- no real conversation content was
  copied anywhere.
- `src/routewise/proxy.py` and `src/routewise/ledger.py` in this repo.
- `~/.hermes/sessions/*.json` directory listing and top-level key names only
  (these are `request_dump_*` debug captures with keys
  `timestamp, session_id, reason, request, error`; they are not the durable
  conversation store and were not used as a schema reference).

How Hermes stores a conversation
---------------------------------
Hermes's canonical transcript store is a per-owner SQLite `state.db`
(`gateway/session_transcript.py: SessionTranscriptMixin`). Each message row is
built by `transcript_append_kwargs()` with (at minimum): `session_id`, `role`,
`content`, `tool_name`, `tool_calls`, `tool_call_id`, `platform_message_id`
(falls back to `message_id`), `observed`, `timestamp`, `api_content` (the
exact bytes sent to the provider, for prompt-cache-stable replay), and
assistant-only fields (`reasoning`, `reasoning_content`, `codex_message_items`,
...). Sessions can be rerouted under compression (`advance_compression_session`,
`_follow_reroutes`) -- a `session_id` is not permanently stable across a
compression boundary, only the compression tip is. On a broken/replaced
`state.db`, pending messages are spooled and later replayed
(`gateway/shutdown_flush.py`), so append order, not wall-clock arrival, is
authoritative.

Identifiers available to correlate a turn:
- `session_id` (durable; may be rerouted via `advance_compression_session`,
  so the id a message was written under can later resolve to a different
  live id through `get_compression_tip`/`_follow_reroutes`).
- `platform_message_id` per message (present on the delivered assistant row
  when the surface that showed it to the user supplied one).
- `timestamp` per message (fallback only; see risks below).

How a turn flows through routewise
------------------------------------
1. Hermes calls the OpenAI-compatible endpoint `/v1/chat/completions` on the
   loopback routewise proxy (`model: "auto"`). It already can (and for this
   feature, must) set `X-Routewise-Session` (`proxy.py: session_key()`); without it,
   `session_key()` falls back to a SHA-256 hash of the first user message,
   which is stable across tool-call follow-ups but not something an importer
   can derive without the exact first user text. `proxy.py: handle_post()`
   then hashes whatever `session_key()` returns into `sid =
   sha256(...)[:12]` before it ever reaches the ledger -- so `events.session`
   is already a one-way, local-only, opaque id; it is never the raw Hermes
   `session_id` and cannot be reversed to it.
2. `choose_route()` picks a provider/model (legacy single route or
   `subscription_pool`); `run_subscription()`/`openrouter()` make the real
   upstream call and write a `ledger.record(..., kind="inference", ...)` row
   with provider, model, workload, status and usage. `choose_route()` also
   writes one `kind="decision"` row per real Jev decision-model call -- this
   is routing metadata, never the delivered answer, and must never be
   confused with one.
3. The response is returned to Hermes as `model: "auto"` (the real
   provider/model is in the ledger, not in anything sent back to the client),
   and Hermes persists it into the session's transcript via
   `append_to_transcript()`/`transcript_append_kwargs()` as above.

Ambiguity sources ("who actually answered" is not always one row)
-------------------------------------------------------------------
- **Subscription failover** (`run_subscription()`): a quota/auth failure
  (401/402/403/429) on one credential writes a `kind="inference",
  status="error"` row and tries the next candidate; only the credential that
  finally succeeds writes `status="complete"`. Multiple ledger rows can thus
  exist for one user-visible turn; only the `complete` one produced the
  delivered text.
- **Mid-request degrade to budget** (`run_subscription()` exhausting every
  subscription candidate calls `self.openrouter(...)` for the same turn): the
  subscription attempts' `error` rows and the OpenRouter `complete` row are
  all for the same turn but different providers.
- **Streaming** (`openrouter()` with `body["stream"]`): chunks are forwarded
  as they arrive and the ledger write happens once, after the stream
  completes or errors; a client that aborts mid-stream can leave no
  `complete` row at all even though partial text reached the user.
- **Concurrent requests on one session key**: nothing in `proxy.py` prevents
  two overlapping HTTP calls from resolving to the same `sid` (e.g. a client
  retry that didn't cancel the first attempt); without a per-turn id, their
  ledger rows are only distinguishable by `ts` proximity, which is exactly
  the "timestamp-only guessing" this plan forbids.
- **Decision vs. inference rows**: a session with retries can have several
  `kind="decision"` rows interleaved with `kind="inference"` rows at close
  timestamps; only `kind="inference", status="complete"` rows are candidates
  for "what the user saw".

Linkage design introduced in this stage
-----------------------------------------
Additive, non-breaking changes only (`src/routewise/ledger.py`):
- `events` gained one more additive column, `turn_id TEXT DEFAULT ''`, via the
  same per-column `ALTER TABLE ... ADD COLUMN` pattern already used for
  `reason`/`model_reason`/`route`. Existing rows get `''` and remain readable
  by every existing caller; `ledger.record(...)` takes a new, optional,
  trailing keyword `turn_id=''`, so every existing call site (unchanged in
  this stage besides passing the new value) and every existing test
  (`tests/test_ledger.py`) keeps working untouched.
- `proxy.py: handle_post()` computes one opaque `turn_id` per HTTP request:
  the caller's own `X-Routewise-Turn` header value when present (so an opted-in
  Hermes session can send a value derived from the `platform_message_id` it
  is about to persist for the delivered answer -- never the raw text), else a
  locally generated `uuid4().hex`. That same `turn_id` is threaded through
  `choose_route()`, `run_subscription()` and `openrouter()` so every ledger
  row written for one HTTP call (the failed attempts and the one that
  succeeded) shares it. This does not touch routing/selection logic: it is
  pure telemetry plumbing on top of the existing `record_event()` calls.
- `src/routewise/evolution/linkage.py` (new, read-only, no routing imports)
  defines attribution purely in terms of that column: a `turn_id` is
  **attributed** when it has exactly one `kind='inference' AND
  status='complete'` row; any other count (zero, e.g. every attempt failed or
  the client never got a turn_id through; or more than one, e.g.
  indistinguishable concurrent fallback) is **unattributed**. `join_coverage()`
  is a pure function over ledger-shaped rows (reusable by a future historical
  importer, by tests, and directly against the real ledger via
  `ledger_join_coverage()`), so a dry-run import can report "N of M turns
  joined" without ever falling back to timestamp proximity.

v1 scope: opted-in Hermes sessions only
------------------------------------------
This design assumes the calling client passes a header per turn and, when it
wants durable join-ability, a stable value in `X-Routewise-Turn`. That is true for
Hermes once it is updated to send one (not yet done as part of this stage --
no Hermes-side change was made or needed for this stage's deliverables). Any
other OpenAI-compatible client of this proxy (a bare `curl`, a different
harness) gets only the locally generated per-request `uuid4()` fallback,
which makes every ledger row trivially "attributed" to itself but gives an
importer nothing to join against that client's own stored conversation,
because that client's storage schema, message ids and retry semantics have
not been verified here. **v1 therefore supports only opted-in Hermes
sessions; every other client is explicitly unsupported pending a verified
adapter for its own identifier and fallback semantics** -- this document does
not guess at them.
