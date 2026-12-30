import { call } from './client'
import type { MatrixModel, RouteCandidate } from './types'

export const profiles = ['auto-fast', 'auto-quality', 'auto-economy', 'auto-coding', 'auto-reasoning', 'auto-worker', 'auto-orchestrator']
export const roles = ['orchestrator', 'worker', 'reviewer'] as const
export type Role = typeof roles[number]
export type Catalog = { enabled?: boolean; allow?: string[]; deny?: string[] }
export type ProfilePool = { name: string; models: string[] }
export type Profile = { enabled: boolean; strategy?: typeof profiles[number]; pools?: Record<string, ProfilePool>; active_pool?: string }

export type OrchestrationMatrixRow = MatrixModel & { tools?: boolean; vision?: boolean }
export type Profiles = Record<string, Profile>
export type Agent = { role: Role; model: string; rules: { version: number; content: string }[] }
export type Graph = { nodes: Record<string, string>; edges: [string, string][] }
export type Client = { enabled: boolean; agents?: string[]; workflows?: string[]; integration?: 'hermes' | 'opencode' | 'codex' | 'claude' }
export type Budget = { max_tokens?: number; max_cost_microusd?: number; max_depth?: number }
export type Provider = { max_concurrent?: number; requests_per_minute?: number; cooldown_ms?: number }
export type Scheduler = { auto_max_tokens?: number; max_concurrent?: number; root_reserve?: number; max_queue?: number; queue_timeout_ms?: number; agent?: Budget; orchestration?: Budget; providers?: Record<string, Provider> }
export type Orchestration = { catalog: Catalog; profiles: Profiles; agents: Record<string, Agent>; workflows: Record<string, Graph>; clients: Record<string, Client>; scheduler: Scheduler }
export type SubscriptionCandidate = RouteCandidate & { credential: string }
export type Options = { administrator: boolean; models: string[]; subscription_candidates?: SubscriptionCandidate[] }
export type RunStatus = 'active' | 'complete' | 'failed' | 'cancelled' | 'interrupted'
export type RunSummary = { id: string; status: RunStatus }
export type Start = { workflow: string; input: string; parallelism: number; subscription_only: boolean }
export type Run = RunSummary & { orchestration_id: string; request: Start; created_at: number; finished_at?: number; nodes: Record<string, RunNode>; result?: Record<string, string> }
export type RunNode = { status: string; dependencies: string[]; agent_id: string; role: Role; requested_model: string; actual_model?: string; selected_model?: string; provider?: string; rule_version: number; rule: string; priority: number; depth?: number; started_at?: number; sent_at?: number; finished_at?: number; event_id?: number; output?: string }
export type Event = { event_id: number; parent_event_id: number | null; orchestration_id: string; agent_id: string; client_id: string; role: Role; depth: number; rule_version: number; ts: number; status: string; provider: string; model: string; requested_model?: string; total_tokens: number | null; cost_usd: number | null; cost_basis: string; latency_ms: number | null; error_class: string | null }
export type Monitor = { runs: Event[]; scheduler?: { active: number; active_children: number; queued: number; providers: Record<string, { active: number; recent_requests: number; reserved_requests: number; cooldown_remaining_ms: number }> } }

export const recordPath = (section: 'agents' | 'workflows' | 'clients' | 'runs', id: string) => `${section}/${encodeURIComponent(id)}`
export const orchestrationApi = {
  get: <T>(path: string, signal: AbortSignal) => call<T>(`/api/orchestration${path ? `/${path}` : ''}`, undefined, 'GET', signal),
  put: <T>(path: string, body: unknown, signal: AbortSignal) => call<T>(`/api/orchestration/${path}`, body, 'PUT', signal),
  remove: (path: string, signal: AbortSignal) => call<unknown>(`/api/orchestration/${path}`, undefined, 'DELETE', signal),
}
