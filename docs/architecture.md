# Architecture and request flow

## Rust source layout

Routewise is one Cargo package and one release binary. `src/main.rs` wires the CLI and server; the Rust modules are grouped by responsibility:

| Module | Owns |
| --- | --- |
| `src/api/` | Axum ingress, request and SSE response handling, dashboard and orchestration HTTP endpoints |
| `src/application/` | Chat execution and failover, orchestration scheduling and runs, compaction and session handoff |
| `src/routing/` | Model catalog and matrix, eligibility and pool ranking, route decisions and validation |
| `src/upstream/` | Provider HTTP transports, subscription CLI and ACP adapters, subprocess lifetimes |
| `src/access/` | Managed keys, dashboard accounts, provider credentials and credential health |
| `src/persistence/` | State paths, SQLite ledger, live events and flow history |
| `src/cli/` | Install and diagnostic commands |

For a chat request, start at `api::server`, follow `application::proxy` into policy and the chosen upstream, then follow the response and usage back through the response sink and ledger. The directory boundaries are not yet dependency boundaries: the application still uses the HTTP layer's `App`, `Req` and `Sink` types, and routing still calls provider adapters. Keep changes in the module that owns the behavior rather than widening the crate root with aliases.

The checked-in example enables `subscription_pool`. A client's visible model remains `auto`; the selected upstream provider/model can differ for each request. The routing decision backend is configurable, so this diagram shows the shipped default rather than a universal provider guarantee.

```mermaid
flowchart LR
    subgraph Client["Client on the same machine"]
        H["Hermes / MarsAgent<br/>provider routewise, model auto"]
        O["OpenCode<br/>routewise/auto"]
    end

    H -->|"OpenAI Chat Completions + managed API key"| P
    O -->|"OpenAI Chat Completions + managed API key"| P

    subgraph Router["Routewise · 127.0.0.1:8766"]
        P["HTTP proxy<br/>authenticate request"]
        D["Decision backends<br/>Jev classification"]
        C["Candidate pool<br/>capability matrix · account limits ·<br/>usage share · credential health"]
        S["Select validated upstream model"]
        F["Upstream transport / failover"]
        L["Local usage ledger and auth health"]
        P --> D --> C --> S --> F
        F --> L
    end

    D -->|"First 4,000 chars of a new user message<br/>plus routing questions"| J["OpenRouter Jev Decisions API<br/>or configured fallback backend"]
    J --> D
    F --> U["Selected upstream provider<br/>subscription · OpenRouter metered fallback<br/>(budget-weighted when Budget route is on)"]
    U --> F -->|"Chat Completions response<br/>visible model remains auto"| P
    P --> H
    P --> O

    R["var/routes.json<br/>machine policy (not committed)"] -.-> D
    R -.-> C
    M["var/capability_matrix.json<br/>generated locally"] -.-> C
    A["Hermes-managed upstream auth<br/>secrets stay outside the repo"] -.-> F
```

## Installation flow

```mermaid
flowchart TD
    A["Clone repository"] --> B["scripts/install.sh<br/>Rust toolchain + bin/routewise"]
    B --> C["Run unit tests (cargo test)"]
    C --> D["Authenticate required upstream providers"]
    D --> E["Review routes policy<br/>keep Premium spending off unless explicitly allowed"]
    E --> F["Register Hermes/OpenCode integration"]
    F --> G["Start scripts/serve.sh or configured supervisor"]
    G --> H{"Health and models endpoints respond?"}
    H -->|"No"| T["Inspect listener, port, policy, and logs<br/>without exposing credentials"]
    T --> G
    H -->|"Yes"| I{"Real routewise/auto completion succeeds?"}
    I -->|"No"| U["Check upstream auth, model matrix,<br/>decision backend, quota, and failover"]
    U --> G
    I -->|"Yes"| V["Select hermes-auto in Hermes<br/>or routewise/auto in OpenCode"]
    V --> W["Installation verified<br/>default model changed only by explicit selection"]
```

## Dashboard serving

The dashboard is a separate React + TypeScript + Vite project in `dashboard/`
whose build output is committed under `data/dashboard/`, so an install never
needs Node at runtime. The proxy serves it directly and returns 404 when
the build is absent.

```mermaid
flowchart TD
    Dev["dashboard/ source<br/>React + TypeScript + Vite"] -->|"npm run build"| Build["data/dashboard/<br/>index.html + hashed assets/ (committed)"]
    Build -->|"read from the checkout"| Wheel["bin/routewise<br/>(no Node at runtime)"]

    Req["GET /dashboard or /dashboard/assets/*"] --> Chk{"Build dir present?"}
    Chk -->|"yes"| React["Serve React index.html / asset<br/>script-src 'self', no unsafe-inline<br/>index: no-store · assets: immutable"]
    Chk -->|"no"| Missing["404 dashboard not installed"]
    React --> Guard["Loopback Host check · foreign-Origin reject<br/>path-traversal/extension allowlist · nosniff · frame-ancestors none"]
    Guard --> Resp["200 response, or 404<br/>(never 403 — a prober learns nothing)"]

    UI["Dashboard UI"] -->|"e-mail + password"| Sess["POST /api/session -> HttpOnly cookie"]
    Sess --> API["/api/config · /api/stats · /api/integrations/*"]
    API --> Mgmt["src/api/management.rs<br/>authenticated route/ledger/integration reads+writes"]
```

Detail and the full `/api/*` contract: [docs/README-dashboard.md](README-dashboard.md).

## Configuration boundaries

- `data/routes.example.json` is the tracked default policy.
- `var/routes.json` is machine policy and is ignored by Git. If absent, the shipped example is read.
- `var/capability_matrix.json` is generated locally. The default pool requires it for model ranking; do not treat a checked-in example as machine-specific benchmark evidence.
- Keep `routewise-token` private on the server. Only active Client or Shared keys issued in API Keys authenticate clients. Upstream OAuth and API credentials remain in their provider-managed stores.
- Routing recommendations about delegation (`direct`, `single`, `parallel`) do not themselves spawn agents. The client harness controls delegation.
