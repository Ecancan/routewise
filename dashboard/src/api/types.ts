// Types mirror the real server responses exactly (src/persistence/ledger.rs / src/api/management.rs /
// proxy.rs). Never invent fields: every optional/nullable value here reflects
// a case the server actually produces.

export interface Totals {
  events: number
  calls: number
  decisions: number
  known_cost: number
  unknown_cost: number
  input_tokens: number
  output_tokens: number
}

export interface ModelBreakdownRow {
  provider: string
  model: string
  kind: 'inference' | 'decision'
  calls: number
  known_cost: number
  unknown_cost: number
}

export interface DailyRow {
  day: string // YYYY-MM-DD, localtime
  events: number
  known_cost: number
}

export type AccessMode = 'subscription' | 'api' | 'unknown'

export interface RecentEvent {
  ts: number
  session: string
  kind: 'inference' | 'decision' | 'compaction'
  compaction_threshold?: number | null
  compaction_before_tokens?: number | null
  compaction_after_tokens?: number | null
  compaction_method?: string | null
  compaction_summarizer?: string | null
  provider: string
  model: string
  workload: string
  status: string
  reason: string
  model_reason: string
  route: string
  input_tokens: number | null
  output_tokens: number | null
  cost_usd: number | null
  // The three literals ledger::record() is ever called with (proxy.rs); kept
  // narrow instead of `string` so a new basis value is caught at compile time.
  cost_basis: 'reported' | 'unreported' | 'subscription'
  access_mode: AccessMode
  // Who sent the request; '' on rows recorded before client tracking.
  id?: number
  client_machine?: string
  client_os?: string
  client_harness?: string
  client_version?: string
  client_address?: string
  // Failure diagnostics (inference errors only); '' / null on older rows.
  error_class?: string
  error_detail?: string
  latency_ms?: number | null
}

export interface Facet {
  value: string
  count: number
}

export interface ClientModelRow {
  machine: string
  os: string
  harness: string
  version: string
  provider: string
  model: string
  calls: number
  ok: number
  tokens: number
  cost_usd: number
  last_ts: number
}

export interface ActivityResponse {
  days: number
  total: number
  events: RecentEvent[]
  next_before_id: number | null
  facets: { machine: Facet[]; harness: Facet[]; provider: Facet[] }
  clients: ClientModelRow[]
  // False for anonymous viewers: error_detail is blanked until sign-in.
  details_visible?: boolean
}

export interface ActivityFilters {
  machine?: string
  harness?: string
  provider?: string
  kind?: RecentEvent['kind']
  status?: 'complete' | 'error'
  days?: number
  limit?: number
  before_id?: number
}

export interface LatestSuccess {
  ts: number
  provider: string
  model: string
}

export interface Identity {
  machine: string
  hostname: string
  routing_mode: string
}

export interface StatsResponse {
  latest_success: LatestSuccess | null
  totals: Totals
  models: ModelBreakdownRow[]
  daily: DailyRow[]
  recent: RecentEvent[]
  identity: Identity
}

export type RoutedProvider =
  | 'openrouter'
  | 'openai-codex'
  | 'anthropic'
  | 'opencode-console'
  | 'opencode-go'
  | `custom-${string}`

export interface RouteCandidate {
  provider: RoutedProvider
  model: string
  credential?: string
}

// A route is either a single candidate or an ordered list of fallback
// candidates (subscription_pool policy ships lists; legacy routes ship a
// single object). Both shapes are valid per management.validate().
export type RouteValue = RouteCandidate | RouteCandidate[]

export interface SelectionPolicy {
  allow_free?: boolean
  minimum_context?: number
  max_input_usd_per_million?: number
  max_output_usd_per_million?: number
}

export interface DecisionBackend {
  provider: RoutedProvider
  model: string
}

export interface PoolSubscription {
  provider: RoutedProvider
  credential?: string
}

export interface PoolSettings {
  matrix?: string
  subscriptions?: PoolSubscription[]
  target_share?: Record<string, number>
  cost_weight?: Partial<Record<'simple' | 'moderate' | 'hard', number>>
  share_alpha?: number
  share_prior_tokens?: number
  limit_used_soft?: number
  limit_used_hard?: number
  limit_alpha?: number
  pace_alpha?: number
  recency_window?: number
  recency_penalty?: number
  imputed_penalty?: number
  shortlist_size?: number
  per_subscription?: number
}

export interface ClaudeWorkerSettings {
  enabled?: boolean
  binary?: string
  workdir?: string
  model?: string
  permission_mode?: 'default' | 'acceptEdits' | 'plan' | 'bypassPermissions'
  allowed_tools?: string[]
  disallowed_tools?: string[]
  max_turns?: number
  timeout_seconds?: number
  workloads?: string[]
  min_difficulty?: 'simple' | 'medium' | 'hard'
  // Claude pool picks may answer requests that carry harness tool schemas.
  pool_with_tools?: boolean
  max_transcript_chars?: number
  max_result_chars?: number
}

export interface RouterConfig {
  context_compaction?: { enabled?: boolean; threshold?: number; summarizer?: { provider: string; model: string } | null }
  decision_model: string
  decision_backends?: DecisionBackend[]
  simple_economy?: boolean
  simple_reset_affinity?: boolean
  quick_action?: { enabled?: boolean; profile?: string }
  budget_enabled?: boolean
  min_confidence: number
  allow_delegation?: boolean
  premium_enabled: boolean
  fallback_free_only?: boolean
  inference_timeout_seconds?: number
  minimum_openrouter_balance_usd: number
  model_selection?: Record<string, SelectionPolicy>
  routes: Record<string, RouteValue>
  routing_mode?: string
  allowed_hosts?: string[]
  pool?: PoolSettings
  claude_worker?: ClaudeWorkerSettings
  // Claude rows use the direct Anthropic transport instead of Claude Code (off by default).
  anthropic_direct?: boolean
  matrix_refresh?: { max_age_seconds?: number }
  custom_providers?: CustomProviderConfig[]
}

// ---- Custom APIs (user-defined OpenAI-compatible providers)

export type CustomBilling = 'per_token' | 'subscription'

export interface CustomModel {
  id: string
  /** OpenRouter model slugs whose benchmark scores this model inherits. */
  benchmark_slugs?: string[]
  input_usd_per_m?: number
  output_usd_per_m?: number
}

export interface CustomProviderConfig {
  id: string
  label: string
  base_url: string
  billing: CustomBilling
  enabled: boolean
  models: CustomModel[]
}

export interface CustomProvider extends CustomProviderConfig {
  key_configured: boolean
  in_pool: boolean
  target_share: number
}

export interface CustomProvidersResponse {
  providers: CustomProvider[]
  max_providers: number
  max_models: number
  default_share: number
}

export interface DiscoveredModel {
  id: string
  suggested_slugs: string[]
}

export interface DiscoverResponse {
  models: DiscoveredModel[]
  benchmarks_available: boolean
}

export interface CustomSaveInput {
  id?: string
  label: string
  base_url: string
  billing: CustomBilling
  enabled: boolean
  models: CustomModel[]
}

export interface CustomSaveResponse {
  status: 'saved' | 'deleted'
  id: string
  providers: CustomProvider[]
  matrix_refresh_started: boolean
}

export type ConfigPatch = Partial<Omit<RouterConfig, never>>

export interface ConfigUpdateResponse {
  status: 'updated'
  config: RouterConfig
}

export interface IntegrationState {
  label: string
  access_mode: 'api' | 'subscription'
  state: string
  signed_in: boolean
  verified?: boolean
  verified_at?: number | null
  device_login?: boolean
  credentials?: string[]
  manage_key?: boolean
  key_present?: boolean
  usage_summary?: string
  usage_only?: boolean
  key_revision?: string
  note: string
}

export type IntegrationId = 'openrouter' | 'openai-codex' | 'opencode-go' | 'claude-code'
export type KeyProvider = 'openrouter' | 'openai-api' | 'anthropic-api'
export type IntegrationsStatus = Record<IntegrationId | KeyProvider, IntegrationState>

export interface DeviceLogin {
  state: 'idle' | 'starting' | 'waiting' | 'complete' | 'failed' | 'cancelled'
  url?: string | null
  code?: string | null
  started_at?: number | null
  finished_at?: number | null
  message?: string | null
}

export interface DashboardUser {
  email: string
  must_change_password: boolean
  created_at: number | null
  password_changed_at: number | null
}

export interface MatrixStatus {
  matrix_last_build_at: number | null
  matrix_age_seconds: number | null
  matrix_refresh_running: boolean
  matrix_stale: boolean
}

export interface SystemInfo {
  machine: string
  hostname: string
  revision: string | null
  config_path: string
  token_fingerprint: string | null
  matrix: MatrixStatus
  session_hours: number
}

export interface LimitWindow {
  label: string
  used_percent: number | null
  reset_at?: number | null
  status?: string
  observed_at?: number
}

export type LimitsResponse = Record<string, LimitWindow[]>

// Mirrors management::evolution_report() / evolution/metrics.rs exactly. A
// window's own stats (accepted/rejected/etc.) share this shape whether they
// are the current window or nested under `prior_window`; only the outer
// row carries provider/model/workload/delta_pp/min_sample.
export interface EvolutionWindowStats {
  accepted: number
  rejected_rework: number
  positive_reasoning: number
  unknown: number
  unattributed: number
  coverage: number | null
  first_pass_rate: number | null
  window_start: number
  window_end: number
}

export interface EvolutionRow extends EvolutionWindowStats {
  provider: string
  model: string
  workload: string
  prior_window: EvolutionWindowStats
  delta_pp: number | null
  min_sample: number
}

export interface MatrixModel {
  provider: string
  model: string
  available: boolean
  probe_error?: string
  benchmark_slugs?: string[]
  /** Percentile 0–1 among benchmarked models, per workload. */
  quality: Record<string, number>
  /** Workloads whose score was estimated because no benchmark covered the model. */
  imputed?: string[]
  blended_usd_per_m?: number | null
  free?: boolean
  /** Relative plan burn, 0 cheapest to 1 most expensive. */
  quota_cost?: number
  cost_imputed?: boolean
}

export interface MatrixBenchmark {
  metric: string
  source: string
  population: number
}

export interface MatrixResponse extends MatrixStatus {
  generated_at: number | null
  workloads: string[]
  benchmarks: Record<string, MatrixBenchmark>
  models: MatrixModel[]
  pool_providers: string[]
  routing_mode: string
  fallback_free_only: boolean
}

export interface EvolutionResponse {
  rows: EvolutionRow[]
}

export interface ApiErrorBody {
  error: { message: string }
}

export class ApiError extends Error {
  status: number
  readonly hasErrorBody: boolean
  constructor(status: number, message: string, hasErrorBody = false) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.hasErrorBody = hasErrorBody
  }
}
