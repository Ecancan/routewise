import { useState } from 'react'
import type { FormEvent } from 'react'
import { ApiError } from '@/api/client'
import type { StatsResponse } from '@/api/types'
import { Mark } from '@/components/app/Mark'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Field } from '@/components/app/Field'
import { RoutePath } from '@/components/app/RoutePath'
import { StatusDot } from '@/components/app/StatusDot'
import { formatRelative } from '@/lib/format'
import { useSession } from '@/state/session-context'
import { requiresAccount, ROUTES } from '@/state/route'
import type { PageId } from '@/state/route'

interface LoginPageProps {
  stats: StatsResponse | null
  next: PageId
}

export function LoginPage({ stats, next }: LoginPageProps) {
  const session = useSession()
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const last = stats?.latest_success ?? null

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setPending(true)
    setError(null)
    const value = password
    setPassword('')
    try {
      await session.signIn(email.trim(), value)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Sign-in failed')
    } finally {
      setPending(false)
    }
  }

  return (
    <main className="grid min-h-svh place-items-center px-6 py-16">
      <div className="enter w-full max-w-[380px]">
        <div className="mb-10 flex items-center gap-2.5">
          <Mark className="size-6" />
          <span className="text-[17px] font-medium tracking-[-0.01em]">Routewise</span>
        </div>
        <h1 className="text-[28px] leading-9 font-medium tracking-[-0.01em]">Sign in to the router</h1>
        <p className="mt-2 text-subtle">
          {requiresAccount(next) ? `Sign in to continue to ${ROUTES[next].label}` : 'Routes, subscriptions, limits and accounts for every harness that asks for auto'}
        </p>

        <form onSubmit={submit} className="mt-8 grid gap-4" noValidate>
          <Field label="E-mail">
            {(id) => (
              <Input
                id={id}
                type="email"
                autoComplete="username"
                autoFocus
                required
                value={email}
                onChange={(e) => setEmail(e.target.value)}
              />
            )}
          </Field>
          <Field label="Password" error={error}>
            {(id, describedBy) => (
              <Input
                id={id}
                type="password"
                autoComplete="current-password"
                required
                value={password}
                aria-describedby={describedBy}
                aria-invalid={error ? true : undefined}
                onChange={(e) => setPassword(e.target.value)}
              />
            )}
          </Field>
          <Button type="submit" size="lg" className="mt-2 h-10" disabled={pending || !email || !password}>
            {pending ? 'Signing in' : 'Sign in'}
          </Button>
        </form>

        <div className="mt-10 space-y-2 border-t pt-5">
          <StatusDot tone={stats ? 'live' : 'off'} label={stats ? 'Router reachable' : 'Router not reachable'} />
          {last ? (
            <div className="flex min-w-0 items-center gap-2 text-[13px] text-muted-foreground">
              <span className="shrink-0">Last routed {formatRelative(last.ts)}</span>
              <RoutePath provider={last.provider} model={last.model} className="min-w-0" />
            </div>
          ) : null}
          <p className="text-[12px] text-muted-foreground">
            <a href="#/overview" className="underline-offset-4 hover:text-subtle hover:underline">
              Continue to the public overview
            </a>
          </p>
        </div>
      </div>
    </main>
  )
}
