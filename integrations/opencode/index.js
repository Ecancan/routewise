// OpenCode v2 server plugin. Install only after both providers are connected.
// Supported API: https://opencode.ai/v2/docs/build/plugins/server
import { Plugin } from "@opencode/plugin"
import { spawn } from "node:child_process"
import { existsSync } from "node:fs"
import { fileURLToPath } from "node:url"

// The checkout's binary (scripts/install.sh builds it); ROUTEWISE_BIN overrides, PATH is the fallback.
const checkoutBin = fileURLToPath(new URL("../../bin/routewise", import.meta.url))
const routerBin = process.env.ROUTEWISE_BIN || (existsSync(checkoutBin) ? checkoutBin : "routewise")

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
