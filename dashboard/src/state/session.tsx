import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { toast } from 'sonner'
import { api, advanceSession, watchSessionExpiry } from '@/api/client'
import type { DashboardUser } from '@/api/types'
import { SessionContext } from './session-context'
import type { AuthStatus } from './session-context'

interface SessionState {
  status: AuthStatus
  user: DashboardUser | null
  generation: number
}

/** The HttpOnly cookie is authoritative; no credentials are stored by the UI. */
export function SessionProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<SessionState>({ status: 'checking', user: null, generation: 0 })
  const current = useRef(state)
  const signingIn = useRef(false)
  const transition = useCallback((status: AuthStatus, user: DashboardUser | null = null) => {
    const next = { status, user, generation: advanceSession() }
    current.current = next
    setState(next)
  }, [])

  const expire = useCallback(() => {
    if (current.current.status === 'signed_in') transition('signed_out')
  }, [transition])

  useEffect(() => {
    const unwatch = watchSessionExpiry(expire)
    let alive = true
    const initial = current.current
    void api.me().then(
      (user) => { if (alive && current.current === initial) transition('signed_in', user) },
      () => { if (alive && current.current === initial) transition('signed_out') },
    )
    return () => { alive = false; unwatch() }
  }, [expire, transition])

  const signIn = useCallback(async (email: string, password: string) => {
    if (signingIn.current || current.current.status === 'signed_in') throw new Error('Sign-in already started')
    const before = current.current
    signingIn.current = true
    try {
      const user = await api.signIn(email, password)
      if (current.current === before) transition('signed_in', user)
    } finally {
      signingIn.current = false
    }
  }, [transition])

  const signOut = useCallback(async () => {
    if (current.current.status !== 'signed_in') return
    transition('checking')
    try {
      await api.signOut()
    } catch {
      toast.error('Could not confirm sign-out with the router')
    } finally {
      transition('signed_out')
    }
  }, [transition])

  const setUser = useCallback((user: DashboardUser) => {
    if (current.current.status === 'signed_in' && current.current.user?.email === user.email) {
      transition('signed_in', user)
    }
  }, [transition])

  const value = useMemo(() => ({ ...state, signIn, signOut, setUser, expire }), [state, signIn, signOut, setUser, expire])
  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>
}
