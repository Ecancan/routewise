# Routewise client setup

Use an active Client or Shared key from **API Keys**, with explicit model access. Never use the server `routewise-token` file, even on loopback.

On the **client machine** (macOS or Linux, curl and Node.js 22+), open **API Keys → Set up a client** and copy the install or device test command into a terminal in any folder. No checkout is needed. Both commands download `/install-client.sh` from the selected Routewise origin and execute it locally. Only run code from a trusted server. The installer unpacks the bundled modules in a private temporary directory and removes them on exit. It does not install Node.js.

For development, the equivalent commands below run from a trusted Routewise checkout. The client uses an existing Routewise proxy: either `http://127.0.0.1:8766` on this machine, or a trusted remote HTTPS origin. Do not append `/v1` to `--url`. The installer does not start a server or require SSH, a VM, npm, or a Hermes installation.


```sh
node integrations/clients/setup.mjs --client openidea --url https://routewise.example --dry-run
node integrations/clients/setup.mjs --client openidea --url https://routewise.example --apply
node integrations/clients/setup.mjs --client openidea --url https://routewise.example --test
```

- **Dry run** is the default. It shows intended destinations and does not prompt, write, or contact the server.
- **Apply** prompts without echo for the target's Routewise **client bearer**, not a provider key or panel login. It verifies access and obtains the installed model list from `GET /v1/models` before writing. An empty list grants no routes and cannot be installed. `--model <exact-id>` selects a model for ACP/exports; otherwise `auto` is preferred when advertised, then the first advertised ID. It does not change an IDE or CLI's default selection.
- **Test** performs the real bearer request. It reuses only the token installed for this client kind and origin, or prompts when none is present. ACP targets also start the local stdio bridge and perform ACP v1 `initialize` and `session/new`; without an installed token they probe a temporary copy. `--token-stdin` is an explicit noninteractive alternative for a trusted pipe (it uses the temporary bridge for ACP tests). Neither test path sends a prompt or proves inference/subscription availability. Discovery does not follow redirects.

## Client targets

| `--client` | What `--apply` does |
| --- | --- |
| `openidea` | Registers a local ACP command in [OpenIDEA's custom agent TOML](https://openidea.sh/en/guide/agents), under `ai.l0ng.openidea/agents/routewise.toml` in the app configuration directory. |
| `zed` | Merges a [custom external agent](https://zed.dev/docs/ai/external-agents#custom-agents) into `agent_servers` in `$XDG_CONFIG_HOME/zed/settings.json` (`~/.config` by default). |
| `jetbrains` | Merges a [custom ACP agent](https://www.jetbrains.com/help/ai-assistant/acp.html) into AI Assistant's `~/.jetbrains/acp.json`. |
| `opencode` | Merges `routewise` into the [global JSON/JSONC config](https://opencode.ai/docs/config/), keeping other providers and the default model. Supports `provider/npm/options` in 1.x and [`providers/package/settings`](https://opencode.ai/docs/providers/#custom) in 2.x. If the config doesn't identify its schema, the installer checks `opencode --version`; use `--opencode-major 1` or `2` to override detection. Select `routewise/auto` when advertised, or another advertised model. Reapply to refresh its local catalog. |
| `acp` | Exports `connection.json` with `agent.command`, `agent.args` and `agent.env` for generic stdio ACP clients. The command and script paths are absolute and local. The default invocation reads its adjacent private configuration; append `--env` after the script to explicitly supply the exported `ROUTEWISE_URL`, `ROUTEWISE_TOKEN_FILE` and optional `ROUTEWISE_MODEL` instead. |
| `openai` | Exports `connection.json` with `baseURL` (already ends in `/v1`), exact `models`, selected `model`, and `tokenFile`. Use the latter as the API-key file in an OpenAI-compatible Chat Completions SDK/client. |
| `hermes` | Exports `model-alias.yaml` using [Hermes custom model alias](https://hermes-agent.nousresearch.com/docs/integrations/providers) fields. Merge the `routewise-client` member into your active profile's `model_aliases`, set `ROUTEWISE_CLIENT_API_KEY` from the private file via your secret environment or Hermes `.env`, and select `/model routewise-client`. The installer does not edit your Hermes profile. |
| `vscode` | Exports settings for [Cline (`saoudrizwan.claude-dev`)](https://docs.cline.bot/provider-config/openai-compatible). In Cline, choose **OpenAI Compatible**, use the exported **Base URL** and **Model ID**, and enter the bearer from its private file in Cline's **API Key** field. It does not install the extension or write VS Code settings. |

The ACP bridge is text-only. Select **Routewise** in the IDE's agent picker after opening or reloading the IDE. The proxy must allow ACP bridge traffic for actual turns; a successful stdio handshake does not check that setting. Ordinary Auto decisions may send up to 4,000 prompt characters to OpenRouter/Jev; conversation history and attachments can be sent to the provider that executes the request.

Export files live under `$XDG_DATA_HOME/routewise/clients/<kind>` (default `~/.local/share`). Adapter copies and mode-`0600` credentials live in private mode-`0700` subdirectories specific to the client kind and origin, not in the checkout. Keep the installed Node runtime available at its recorded path. Use a separate Routewise token per client; do not paste it into a command, ticket, or shared config. Run `--apply` with the replacement token after a rotation. Re-applying identical inputs does not rewrite files; previous settings are saved beside the changed config as private `*.routewise-*.bak` files. Tokens are not backed up on replacement. The installer refuses symlinked destinations, malformed config, and pre-existing unowned Routewise registrations rather than silently replacing them. Review and rename a conflicting entry before applying.

## Fixture tests

```sh
node --test integrations/clients/setup.test.mjs
node integrations/acp/test.mjs
```

Fixtures use isolated HOME directories and a synthetic authenticated HTTP server. The IDE registration tests launch the saved local processes through stdio and verify a fixture turn; they do not launch or change a real IDE.
