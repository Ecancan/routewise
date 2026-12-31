import { useCallback, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { Plus, X } from 'lucide-react'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { api } from '@/api/client'
import type { DashboardUser, RouterConfig } from '@/api/types'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { ConfigLoadState } from '@/components/app/ConfigLoadState'
import { Empty } from '@/components/app/Empty'
import { Field } from '@/components/app/Field'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { SaveBar } from '@/components/app/SaveBar'
import { StatusDot } from '@/components/app/StatusDot'
import { formatRelative } from '@/lib/format'
import { useConfigEditor } from '@/state/config-context'
import { useSession } from '@/state/session-context'
import { usePolling } from '@/state/usePolling'

const KEYS = ['allowed_hosts'] as const satisfies readonly (keyof RouterConfig)[]
const HOST_RE = /^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]([a-z0-9-]{0,61}[a-z0-9])?$/

export function AccessPage() {
  return (
    <>
      <PageHeader title="Access" description="Who can sign in to this panel and which host names may serve it" />
      <div className="grid gap-3">
        <AccountsPanel />
        <HostsPanel />
      </div>
    </>
  )
}

function AccountsPanel() {
  const session = useSession()
  const fetchUsers = useCallback(() => api.users(), [])
  const users = usePolling<{ users: DashboardUser[] }>(fetchUsers, 60_000, false, session.expire)
  const [busy, setBusy] = useState(false)

  const inFlight = useRef(false)
  const act = async (fn: () => Promise<{ users: DashboardUser[] }>, done: string) => {
    if (inFlight.current) return false
    inFlight.current = true
    setBusy(true)
    try {
      const result = await fn()
      if (!Array.isArray(result?.users)) throw new Error('Unconfirmed account change')
      users.replace(result)
      notifySaved(done)
      return true
    } catch (err) {
      notifySaveError(err)
      return false
    } finally {
      inFlight.current = false
      setBusy(false)
    }
  }

  return (
    <Panel
      title="Accounts"
      description="Sign in to the panel with your email and password. Clients use keys you create in API Keys."
      actions={<PasswordDialog mode="add" busy={busy} onSubmit={(email, password) => act(() => api.addUser(email, password), 'Account added')} />}
      bodyClassName="p-0 pt-4"
    >
      {!users.data ? (
        <Empty>{users.error ?? 'Loading'}</Empty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              <TableHead className="pl-5">E-mail</TableHead>
              <TableHead>Password</TableHead>
              <TableHead>Changed</TableHead>
              <TableHead className="pr-5 text-right">
                <span className="sr-only">Actions</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {users.data.users.map((user) => {
              const self = user.email === session.user?.email
              return (
                <TableRow key={user.email}>
                  <TableCell className="pl-5">
                    {user.email}
                    {self ? <span className="text-muted-foreground"> · you</span> : null}
                  </TableCell>
                  <TableCell>
                    <StatusDot tone={user.must_change_password ? 'warn' : 'live'} label={user.must_change_password ? 'Must be changed' : 'Set by owner'} />
                  </TableCell>
                  <TableCell className="font-mono text-[12px] text-muted-foreground">
                    {user.password_changed_at ? formatRelative(user.password_changed_at) : 'Never'}
                  </TableCell>
                  <TableCell className="pr-5 text-right">
                    {self ? (
                      <Button variant="ghost" size="sm" asChild>
                        <a href="#/account">Change password</a>
                      </Button>
                    ) : (
                      <div className="flex justify-end gap-1">
                        <PasswordDialog
                          mode="reset"
                          email={user.email}
                          busy={busy}
                          onSubmit={(email, password) => act(() => api.resetUserPassword(email, password), 'Temporary password updated')}
                        />
                        <AlertDialog>
                          <AlertDialogTrigger asChild>
                            <Button variant="ghost" size="sm" disabled={busy}>
                              Remove
                            </Button>
                          </AlertDialogTrigger>
                          <AlertDialogContent>
                            <AlertDialogHeader>
                              <AlertDialogTitle>Remove {user.email}</AlertDialogTitle>
                              <AlertDialogDescription>Their open sessions end immediately</AlertDialogDescription>
                            </AlertDialogHeader>
                            <AlertDialogFooter>
                              <AlertDialogCancel>Cancel</AlertDialogCancel>
                              <AlertDialogAction onClick={() => void act(() => api.removeUser(user.email), 'Account removed')}>Remove</AlertDialogAction>
                            </AlertDialogFooter>
                          </AlertDialogContent>
                        </AlertDialog>
                      </div>
                    )}
                  </TableCell>
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      )}
    </Panel>
  )
}

function PasswordDialog({
  mode,
  email: fixedEmail,
  busy,
  onSubmit,
}: {
  mode: 'add' | 'reset'
  email?: string
  busy: boolean
  onSubmit: (email: string, password: string) => Promise<boolean>
}) {
  const [open, setOpen] = useState(false)
  const [email, setEmail] = useState(fixedEmail ?? '')
  const [password, setPassword] = useState('')
  const short = password.length > 0 && password.length < 8
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (busy || password.length < 8 || !email.trim()) return
    if (await onSubmit(email.trim(), password)) {
      setOpen(false)
      setPassword('')
      if (!fixedEmail) setEmail('')
    }
  }
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!busy) setOpen(next) }}>
      <DialogTrigger asChild>
        {mode === 'add' ? (
          <Button variant="secondary" size="sm">
            <Plus /> Add account
          </Button>
        ) : (
          <Button variant="ghost" size="sm">
            Set password
          </Button>
        )}
      </DialogTrigger>
      <DialogContent className="sm:max-w-md">
        <form onSubmit={submit} className="grid gap-4">
          <DialogHeader>
            <DialogTitle>{mode === 'add' ? 'Add account' : `Set a password for ${fixedEmail}`}</DialogTitle>
            <DialogDescription>They are asked to choose their own password after signing in</DialogDescription>
          </DialogHeader>
          {mode === 'add' ? (
            <Field label="E-mail">
              {(id) => <Input id={id} type="email" readOnly={busy} autoComplete="off" value={email} onChange={(e) => setEmail(e.target.value)} />}
            </Field>
          ) : null}
          <Field label="Temporary password" error={short ? 'At least 8 characters' : null}>
            {(id, describedBy) => (
              <Input id={id} type="password" readOnly={busy} autoComplete="new-password" aria-describedby={describedBy} value={password} onChange={(e) => setPassword(e.target.value)} />
            )}
          </Field>
          <DialogFooter>
            <Button type="submit" disabled={busy || password.length < 8 || !email}>
              {mode === 'add' ? 'Add account' : 'Set password'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

function HostsPanel() {
  const editor = useConfigEditor(KEYS)
  const hosts = editor.draft?.allowed_hosts ?? []
  const [entry, setEntry] = useState('')
  const current = window.location.hostname
  const remote = !['127.0.0.1', 'localhost', '::1'].includes(current)
  const bad = hosts.find((h) => !HOST_RE.test(h))
  const invalid = bad
    ? `${bad} is not a lowercase DNS name`
    : remote && !hosts.includes(current)
      ? `Keep ${current} in the list or this session loses access`
      : null
  const add = () => {
    const name = entry.trim().toLowerCase()
    if (!name || hosts.includes(name)) return
    editor.update((prev) => ({ ...prev, allowed_hosts: [...(prev.allowed_hosts ?? []), name] }))
    setEntry('')
  }
  return (
    <Panel
      title="Allowed host names"
      description="DNS names served over HTTPS on 443, such as a Tailscale Serve name. Loopback on this machine always works"
    >
      {!editor.draft ? (
        <ConfigLoadState />
      ) : (
        <div className="grid max-w-2xl gap-2">
          {hosts.map((host) => (
            <div key={host} className="flex h-9 items-center justify-between rounded-lg border bg-muted/30 pr-1 pl-3">
              <span className="font-mono text-[13px]">
                {host}
                {host === current ? <span className="font-sans text-muted-foreground"> · this session</span> : null}
              </span>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove ${host}`}
                onClick={() => editor.update((prev) => ({ ...prev, allowed_hosts: (prev.allowed_hosts ?? []).filter((h) => h !== host) }))}
              >
                <X />
              </Button>
            </div>
          ))}
          <form
            className="flex gap-2 pt-1"
            onSubmit={(e) => {
              e.preventDefault()
              add()
            }}
          >
            <Input aria-label="New host name" placeholder="router.tailnet.ts.net" className="font-mono text-[13px]" value={entry} onChange={(e) => setEntry(e.target.value)} />
            <Button type="submit" variant="secondary" disabled={!entry.trim()}>
              Add
            </Button>
          </form>
        </div>
      )}
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard} invalid={invalid} />
    </Panel>
  )
}
