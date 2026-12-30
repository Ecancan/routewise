import { useState } from 'react'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'

import { CLIENT_TARGETS, selectClass, type ClientKind } from './client-targets'

function proxyOrigin(value: string, remote: boolean) {
  const prefix = remote ? 'https' : 'http'
  // Only shell-safe origin characters; reject URL syntax that URL normalizes away.
  const match = /^(https?):\/\/(\[[a-fA-F0-9:]+\]|[a-zA-Z0-9.-]+)(?::[0-9]{1,5})?\/?$/.exec(value.trim())
  if (!match || match[1] !== prefix) return null
  if (!remote && !['127.0.0.1', 'localhost', '[::1]'].includes(match[2].toLowerCase())) return null
  try { return new URL(value.trim()).origin } catch { return null }
}

export function ClientSetup({ kind, setKind }: { kind: ClientKind; setKind: (kind: ClientKind) => void }) {
  const [remote, setRemote] = useState(false)
  const [origins, setOrigins] = useState({ local: 'http://127.0.0.1:8766', remote: '' })
  const mode = remote ? 'remote' : 'local'
  const origin = proxyOrigin(origins[mode], remote)
  const shellOrigin = origin?.includes('[') ? `'${origin}'` : origin
  const command = `node integrations/clients/setup.mjs --client ${kind} --url ${shellOrigin}`
  const target = CLIENT_TARGETS[kind]
  return <Card className="min-w-0">
    <CardHeader>
      <CardTitle>Set up a client</CardTitle>
      <CardDescription>Choose the app and the proxy it should connect to, then create a managed key below.</CardDescription>
    </CardHeader>
    <CardContent className="grid gap-4">
      <div className="grid gap-2">
        <Label htmlFor="client-kind">Client type</Label>
        <select id="client-kind" className={selectClass} value={kind} onChange={event => setKind(event.target.value as ClientKind)}>
          {Object.entries(CLIENT_TARGETS).map(([id, option]) => <option key={id} value={id}>{option.name}</option>)}
        </select>
      </div>
      <fieldset className="space-y-2">
        <legend className="text-sm font-medium">Connection</legend>
        <div className="flex flex-wrap gap-x-5 gap-y-2 text-sm">
          <label className="flex items-center gap-2"><input type="radio" name="client-connection" checked={!remote} onChange={() => setRemote(false)} />Local loopback HTTP</label>
          <label className="flex items-center gap-2"><input type="radio" name="client-connection" checked={remote} onChange={() => setRemote(true)} />Remote HTTPS</label>
        </div>
        <p className="text-sm text-muted-foreground">{remote ? 'Use an existing trusted HTTPS proxy. Do not open a public port or send the token to an untrusted host.' : 'Run the authenticated proxy on the client machine. Plain HTTP is allowed only on loopback.'}</p>
      </fieldset>
      <div className="grid gap-2">
        <Label htmlFor="proxy-origin">Proxy origin</Label>
        <Input id="proxy-origin" value={origins[mode]} placeholder={remote ? 'https://router.example.test' : undefined} spellCheck={false} autoComplete="off" aria-invalid={!origin} aria-describedby={!origin ? 'proxy-origin-error' : undefined} onChange={event => setOrigins(previous => ({ ...previous, [mode]: event.target.value }))} />
        {!origin && <p id="proxy-origin-error" className="text-sm text-destructive">{remote ? 'Enter an HTTPS origin without a path, credentials, query or fragment.' : 'Enter a loopback HTTP origin without a path, credentials, query or fragment.'}</p>}
      </div>
      {target.acp && <p className="text-sm">In both modes, run the adapter on the IDE machine. Set <code>ROUTEWISE_URL</code> to the proxy origin and <code>ROUTEWISE_TOKEN_FILE</code> to a private local token file. No SSH, VM, or Hermes is required.</p>}
      {origin && <div className="grid gap-2 text-sm">
        <p>From the Routewise repository root <strong>on the client device</strong>, run the installer. Paste the token only into its hidden prompt, never into the command, shell history, or a log.</p>
        <pre className="rounded-md bg-muted p-3 whitespace-pre-wrap wrap-anywhere"><code>{command} --apply</code></pre>
        {kind === 'openai' && <p>Base URL: <code className="wrap-anywhere">{origin}/v1</code></p>}
        <p>{target.next}</p>
        <p><strong>Device test:</strong> Check the device’s connection, token, and model discovery without applying changes. This does not send a chat request.</p>
        <pre className="rounded-md bg-muted p-3 whitespace-pre-wrap wrap-anywhere"><code>{command} --test</code></pre>
      </div>}
    </CardContent>
  </Card>
}
