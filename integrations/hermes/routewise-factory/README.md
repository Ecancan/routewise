# Routewise Factory for Hermes — Stage 1 pilot

This plugin is separate from `routewise` (inference) and `routewise-status`. Default off; no installer, provider, model, or routing changes. It does not call an LLM or GitHub, merge, deploy, or use browser cookies. Use only for authorized software work in a server-registered pilot project.

## Opt in on an isolated pilot gateway

- Use one standalone Hermes gateway profile with a **dedicated test bot** and **one authorized private Telegram DM with topics disabled**. Groups, topics, bots, relay ingress, CLI/Desktop, and multiplexed profiles are not supported. Keep the normal Hermes allowlist in force. Do not share the pilot bot with another running gateway.
- Place `routewise-factory/` in that profile's `plugins/` and `hooks/routewise-factory/` in its `hooks/`. Enable just the Factory plugin in the pilot profile without replacing existing plugin settings. The startup hook is required for restart recovery. This uses Hermes' native slash command, startup hooks, and the running gateway's Telegram adapter; test those interfaces on the target Hermes release before enabling the pilot.
- Create the profile's `routewise-factory/` **data** directory (outside `plugins/`), owned by the gateway user, mode `0700`. Create `settings.json` there (mode `0600`). Omit the old `projects` map to discover currently allowed projects from the server. Existing profiles can retain their explicit legacy map until their server and plugin are both upgraded. Example (dummy values):

  ```json
  {
    "origin": "https://routewise-pilot.example.test",
    "telegram_bot_id": "123456789",
    "telegram_user_id": "234567890"
  }
  ```

  `origin` is an HTTPS origin without trailing slash, or literal loopback HTTP for a co-located fixture/pilot. No inferred origin, proxy, redirect, or fallback. The bot ID is not its token. For an ordinary private Telegram DM the user ID is the chat ID.
- Through the authorized secret store, provision the distinct Factory job bearer in `routewise-factory/bearer`, regular mode `0600`, one line `rw_factory_<64 lowercase hex>`. Stage 1 server registration maps the SHA-256 of that bearer to an active dashboard Factory owner. Never reuse a browser session, inference token, or GitHub credential. Hermes uses its existing bot for delivery without reading out or copying the bot credential. Restart only the isolated pilot gateway. Bearer is re-read per request; configuration is read on gateway startup.

## Operate

- `/factory projects` lists project IDs and canonical GitHub repositories available to the active Factory bearer. `/factory start sample <non-sensitive task>` returns the stable job ID on acceptance. In discovery mode the selector can also be exact `owner/repo`; use the stable ID if more than one allowed project maps to the repository. Duplicate inbound delivery uses the same request key and does not run a new job; sending a new Telegram message is a new request. `/factory status <job-id>` reports the last observed state for this route's jobs. `/factory cancel <job-id>` requests cancellation; it may not stop a publishing job. `/factory request <request-id>` checks a submission whose accept reply was unavailable.
- The local SQLite journal stores the task only while submission is unresolved and automatically makes at most one recovery POST, with the same idempotency key, payload, origin and bearer (within 10 minutes). A changed credential, exhausted recovery or ambiguous rejection holds that request and blocks new submissions until operator reconciliation. Do not change owner, move/rebuild the server's durable store, or start under a fresh outbox to resolve a pending intent. Preserve the outbox across restarts. Keep the database and any backups private. Do not send credentials or confidential task text in chats; Hermes/Telegram have their own retention outside this journal.
- The startup hook polls active jobs and persists terminal notices before sending them to the original, still-authorized DM. A successful result includes tested SHA, passing test outcome and the PR link. Failure includes a fixed state/reason without raw task, logs, server error bodies or credentials. V1 success records the `pr_opened` outcome internally; it is not a merged or deployed outcome. A future version can add explicit `merged` or `merge_blocked` terminal outcomes, with a verified merge SHA or allowlisted block reason, without changing how routes or deliveries are correlated. Do not infer either outcome from a PR URL or pass a merge token to Hermes.
- A disconnected/wrong bot or revoked destination receives nothing. Telegram sends have no durable idempotency key: if the process dies or an ambiguous error occurs after the send is claimed, it is recorded as `delivery_unknown`, not automatically resent. `delivered` means Telegram returned a matching message receipt, not that the recipient read it. For `held` or `delivery_unknown`, stop issuing jobs, preserve the journal, correlate the request/job with the server record and read back the exact DM before any operator reconciliation. Do not replay jobs or send a duplicate notification to “verify” delivery.

## Verify

From the repository root, standard library fixtures:

```sh
python3 -B -m unittest discover -s integrations/hermes/tests -v
```

In an isolated Hermes test home, `FACTORY_TEST_HERMES=1 hermes --run-module unittest discover -s "$PWD/integrations/hermes/tests" -v` exercises the real plugin loader, command signature dispatcher and startup hook with fake Telegram and Stage 1 fixture boundaries. Set `FACTORY_TEST_ROUTEWISE_BIN` to an absolute built Stage 1 binary (and `FACTORY_TEST_ROUTEWISE_ROOT` to its source/export root if different from this tree) to also exercise the real Rust API with a synthetic worker and notification sink.

**Live gate:** Use a separately authorized disposable repo, scoped Factory credentials, and the approved pilot Hermes bot/DM. Submit one harmless job from that DM, record its stable job ID, restart the isolated gateway before completion, and independently read back a single result notification in the same DM, correlated to the real test outcome and exact PR head. Verify no new duplicate PR, merge, or deployment for the Stage 1 PR-only job. A poll, local sink receipt, or synthetic PR does not pass that gate.
