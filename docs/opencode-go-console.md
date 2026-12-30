# OpenCode Go credentials

An administrator can save, replace or remove a Go key under **Integrations → OpenCode Go**. New entries default to **Use this key for usage only**. Leave the key blank to edit the saved mode. Saving a new key checks Go quota access, not model permission. The dashboard never returns the key.

- Usage reads prefer the key and use signed-in Console if no key is configured or the key returns 401/403.
- Usage-only keys never serve model calls. Sign in to Console to run models in this mode.
- With model access enabled, Routewise tries the key first. On 401/403 it retries the same model through signed-in Console before normal routing fallback. A rejected credential is deprioritized for an hour. Quota errors (429) do not trigger credential retries.
- Console uses `opencode-console login` on the host. `ROUTEWISE_GO_CONSOLE=0` disables it; `OPENCODE_CONSOLE_CLI` overrides the executable.

The private `opencode-go-key.json` in the Routewise configuration directory overrides `OPENCODE_GO_API_KEY` and the OpenCode `opencode-go` API entry. Removing a key disables external keys in Routewise without altering other applications. Go requests stay on the subscription endpoint. Never enable Extra Usage for this integration.
