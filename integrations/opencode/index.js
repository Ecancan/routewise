// OpenCode v2 server plugin. Install only after both providers are connected.
// Supported API: https://opencode.ai/v2/docs/build/plugins/server
import { Plugin } from "@opencode/plugin"
import { spawn } from "node:child_process"
import { existsSync } from "node:fs"
import { fileURLToPath } from "node:url"

// The checkout's binary (scripts/install.sh builds it); ROUTEWISE_BIN overrides, PATH is the fallback.
const checkoutBin = fileURLToPath(new URL("../../bin/routewise", import.meta.url))
const routerBin = process.env.ROUTEWISE_BIN || (existsSync(checkoutBin) ? checkoutBin : "routewise")

// Routewise management API for live event polling.
const ROUTEWISE_BASE = (process.env.ROUTEWISE_BASE_URL || "http://127.0.0.1:8766").replace(/\/+$/, "")
const ROUTEWISE_API_KEY = process.env.ROUTEWISE_API_KEY || process.env.ROUTEWISE_REMOTE_API_KEY || ""
const LIVE_EVENTS = process.env.ROUTEWISE_LIVE_EVENTS === "true"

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

async function fetchLiveEvents(sessionID, after) {
  if (!ROUTEWISE_API_KEY) return { events: [], done: true, nextAfter: after }
  try {
    const url = `${ROUTEWISE_BASE}/api/worker/live?session=${encodeURIComponent(sessionID)}&after=${after}`
    const headers = {}
    if (ROUTEWISE_API_KEY) headers["Authorization"] = `Bearer ${ROUTEWISE_API_KEY}`
    const res = await fetch(url, { headers, signal: AbortSignal.timeout(5000) })
    if (!res.ok) return { events: [], done: true, nextAfter: after }
    const data = await res.json()
    return {
      events: Array.isArray(data.events) ? data.events : [],
      done: data.done === false ? false : true,
      nextAfter: typeof data.next_after === "number" ? data.next_after : after + (data.events?.length || 0),
    }
  } catch {
    return { events: [], done: true, nextAfter: after }
  }
}

async function pollLiveEventsLoop(sessionID) {
  let after = 0
  let idle = 0
  while (idle < 15) { // ~30 s of idle then stop
    await new Promise((r) => setTimeout(r, 2000))
    const { events, done, nextAfter } = await fetchLiveEvents(sessionID, after)
    if (events.length > 0) {
      idle = 0
      for (const ev of events) {
        const payload = ev.params ?? ev.data ?? ev
        console.info(`[routewise/live] ${ev.method || ev.type || "event"}: ${JSON.stringify(payload).slice(0, 300)}`)
      }
    } else {
      idle++
    }
    after = nextAfter
    if (done) break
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
        // Opt-in live event stream: poll Routewise management API for Claude/Codex
        // progress events emitted during the run. Completions must flow through
        // Routewise (/v1/chat/completions) for events to exist.
        if (LIVE_EVENTS && ROUTEWISE_API_KEY) {
          void pollLiveEventsLoop(event.sessionID)
        }
      } catch (error) {
        // Fail open: leave the previously selected model and OAuth credentials intact.
        console.warn(`[routewise] ${String(error)}`)
      }
    })
    return () => hook.dispose()
  },
})

// Exposed for standalone/live testing of the event stream.
export { fetchLiveEvents, pollLiveEventsLoop }
