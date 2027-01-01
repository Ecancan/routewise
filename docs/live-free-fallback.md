# Live free fallback

Enable `"fallback_free_only": true` in the machine's `var/routes.json`.
This setting replaces the legacy paid budget route after subscription failure or
an empty subscription pool. It does not disable the separately billed Jev
decision requests. With the toggle off, the metered fallback uses the live
OpenRouter catalog (cheapest adequate model when `budget_enabled` is on).

- `catalog.free_models()` revalidates live OpenRouter monetary pricing, text
  output, tool support and context capacity. Its in-memory catalog cache expires
  after one hour. Unknown or nonzero prices are not treated as free.
- Jev chooses among these eligible candidates using workload benchmark scores and
  model descriptions. If Jev fails, the benchmark/recent-model ordering is the
  deterministic fallback; it is not reported as a successful Jev selection.
- If an inference attempt fails before streaming starts, the next verified free
  candidate is tried. No candidate means an error, not a paid DeepSeek call.
- The outbound provider maximum price is zero, and caller-supplied alternate
  model routing/plugins are removed from free fallback requests.
- Subscription quota pressure and provider balance remain separate from monetary
  free status. A low relative `quota_cost` never bypasses paid plan limits.

Check actual inference rows in the ledger rather than `/health` or the newest
Jev decision. A zero-cost successful fallback must have `reason=free_fallback`
and its actual executed model recorded. Daily matrix refresh is distinct from
hourly request-time catalog validation. Native subscription availability must be
tested separately; free fallback can otherwise hide an unavailable adapter.
