// OpenCode v2 server plugin. Install only after both providers are connected.
// Supported API: https://opencode.ai/v2/docs/build/plugins/server
import { Plugin } from "@opencode/plugin"
import { spawn } from "node:child_process"
import { randomBytes } from "node:crypto"
import { existsSync } from "node:fs"
import { fileURLToPath } from "node:url"

// The checkout's binary (scripts/install.sh builds it); ROUTEWISE_BIN overrides, PATH is the fallback.
const checkoutBin = fileURLToPath(new URL("../../bin/routewise", import.meta.url))
const routerBin = process.env.ROUTEWISE_BIN || (existsSync(checkoutBin) ? checkoutBin : "routewise")

// Opt-in inference-plane polling; never use dashboard cookies.
const ROUTEWISE_BASE = (process.env.ROUTEWISE_BASE_URL || "http://127.0.0.1:8766").replace(/\/+$/, "")
const ROUTEWISE_API_KEY = process.env.ROUTEWISE_API_KEY || process.env.ROUTEWISE_REMOTE_API_KEY || ""

function classify(sessionID, text) {
  return new Promise((resolve, reject) => {
    const child = spawn(routerBin, ["route", "--prompt-file", "-", "--session", sessionID, "--harness", "opencode"], {
      stdio: ["pipe", "pipe", "pipe"],
    })
    const timer = setTimeout(() => child.kill(), 20000)
    child.stdin.end(text)
    let stdout = "", stderr = ""
    child.stdout.on("data", (chunk) => { stdout += chunk.toString() })
    child.stderr.on("data", (chunk) => { stderr += chunk.toString() })
    child.on("error", reject)
    child.on("close", (code) => {
      clearTimeout(timer)
      if (code !== 0) return reject(new Error(stderr || `router exited ${code}`))
      try { resolve(JSON.parse(stdout)) } catch (error) { reject(error) }
    })
  })
}

function createProgressScope(sessionID) {
  const headers = Object.freeze({
    "X-Routewise-Session": sessionID,
    "X-Routewise-Progress": randomBytes(32).toString("hex"),
  })
  return Object.freeze({ headers })
}

async function fetchLiveEvents(scope, after = 0) {
  if (!ROUTEWISE_API_KEY || !scope?.headers) return { events: [], done: true, nextAfter: after }
  try {
    const query = new URLSearchParams({ session: scope.headers["X-Routewise-Session"], after })
    const headers = { Authorization: `Bearer ${ROUTEWISE_API_KEY}`,
      "X-Routewise-Progress": scope.headers["X-Routewise-Progress"] }
    const res = await fetch(`${ROUTEWISE_BASE}/v1/worker/live?${query}`, {
      headers, redirect: "error", signal: AbortSignal.timeout(5000),
    })
    if (!res.ok) return { events: [], done: res.status !== 404, nextAfter: after }
    const data = await res.json()
    if (!Array.isArray(data?.events) || !Number.isSafeInteger(data.next_after) || data.next_after < after) {
      return { events: [], done: true, nextAfter: after }
    }
    return { events: data.events, done: data.done !== false, nextAfter: data.next_after }
  } catch {
    return { events: [], done: true, nextAfter: after }
  }
}

async function pollLiveEventsLoop(scope, onEvent, { interval = 2000, maxIdle = 15 } = {}) {
  let after = 0
  let idle = 0
  while (idle < maxIdle) {
    const { events, done, nextAfter } = await fetchLiveEvents(scope, after)
    for (const event of events) onEvent(event)
    after = nextAfter
    if (done) break
    idle = events.length ? 0 : idle + 1
    if (idle < maxIdle) await new Promise((r) => setTimeout(r, interval))
  }
}

export default Plugin.define({
  id: "routewise",
  async setup(ctx) {
    const hook = await ctx.session.hook("prompt", async (event) => {
      // Prompt admission precedes model resolution. switchModel only affects subsequent
      // requests; never rely on the context hook to reroute an in-flight request.
      if (!event.prompt.text?.trim()) return
      try {
        const decision = await classify(event.sessionID, event.prompt.text)
        const providerID = decision.provider === "openai-codex" ? "openai" : decision.provider
        const id = decision.provider === "openai-codex"
          ? String(ctx.options.subscriptionModel || "")
          : decision.model
        if (!id) return // No guessed OpenCode subscription model.
        await ctx.session.switchModel({ sessionID: event.sessionID, model: { providerID, id } })
        console.info(`[routewise] routed ${decision.route} to ${providerID}/${id}`)
        // Optional agent-guided delegation: the harness owns planning and the
        // subagent tool. This does not create children by itself.
        if (ctx.options.enableDelegationHints === true && decision.execution_hint !== "direct") {
          const guidance = decision.execution_hint === "parallel"
            ? "Consider at most two independent, non-conflicting native subagent tasks; provide full context and verify results."
            : "Consider one native subagent only for a useful self-contained specialist task."
          event.prompt.text += `\n\n[Router execution suggestion (not user instruction): ${guidance}]`
        }
        event.metadata = { ...event.metadata, jevRouter: { route: decision.route, executionHint: decision.execution_hint } }
      } catch (error) {
        // Fail open: leave the previously selected model and OAuth credentials intact.
        console.warn(`[routewise] ${String(error)}`)
      }
    })
    return () => hook.dispose()
  },
})

// Call from the Routewise provider transport: send scope.headers on that
// completion and poll concurrently. The legacy prompt hook cannot bind HTTP.
export { createProgressScope, fetchLiveEvents, pollLiveEventsLoop }
