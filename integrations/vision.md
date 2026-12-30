# Opt in to image input for an existing Routewise Auto installation

Only proceed if your router and upstream support image input. Images may leave
this machine; Auto can send the first 4,000 prompt characters to OpenRouter/Jev.
Do not use confidential material. Pulling this repo does not migrate client files.

1. Choose one client. Make a private, permission-preserving backup of its file
   outside the plugin/config directory. Edit a separate copy first. Stop if the
   structure differs, a capability conflicts with local policy, or the file is a symlink.
2. **Hermes:** in `${HERMES_HOME:-$HOME/.hermes}/plugins/model-providers/routewise/__init__.py`
   add `supports_vision=True,` to the Routewise `ProviderProfile` and
   `"supports_vision": True` inside `model_capabilities["auto"]`. Update existing
   keys rather than duplicating them. Compare with [the profile](hermes/routewise/__init__.py);
   do not copy its loopback URL or credential variable over a remote installation.
   Check the copy with `python3 -m py_compile COPY.py`.
3. **OpenCode:** in the active `~/.config/opencode/opencode.json` merge only the
   `attachment`, `tool_call` and `modalities` fields under `provider.routewise.models.auto` from [this fragment](opencode/provider.json)
   into the same existing object. Do not replace the provider or install the switching plugin.
   Check strict JSON with `python3 -m json.tool COPY.json >/dev/null`; for JSONC use
   a JSONC-aware editor and preserve comments.
4. Review privately: only capability fields should differ. Keep names, defaults,
   limits, endpoints, credential references and other providers unchanged. If already
   identical, skip. Otherwise install the reviewed copy with original permissions
   and reopen the client when idle. Select Routewise `auto`, attach a harmless PNG
   with a random word and ask for the word. Confirm the router handled the turn,
   not a client fallback. On failure restore the backup and reopen the client.

Offline metadata checks: `python3 integrations/test_auto.py`. These do not test inference.
