import { useCallback, useEffect, useState } from 'react'
import {
  Activity,
  Blocks,
  ChevronsUpDown,
  Gauge,
  Grid3x3,
  KeyRound,
  LayoutDashboard,
  Layers,
  Lock,
  LogIn,
  LogOut,
  Network,
  PlugZap,
  Route,
  Server,
  ShieldCheck,
  TrendingUp,
  UserRound,
  Workflow,
} from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { api } from '@/api/client'
import type { StatsResponse } from '@/api/types'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger,
  useSidebar,
} from '@/components/ui/sidebar'
import { Mark } from '@/components/app/Mark'
import { StatusDot } from '@/components/app/StatusDot'
import { formatClock } from '@/lib/format'
import { useSession } from '@/state/session-context'
import { requiresAccount, ROUTES, useRoute } from '@/state/route'
import type { PageId } from '@/state/route'
import { usePolling } from '@/state/usePolling'
import { LoginPage } from '@/pages/LoginPage'
import { OverviewPage } from '@/pages/OverviewPage'
import { ActivityPage } from '@/pages/ActivityPage'
import { LiveRoutingPage } from '@/pages/RoutingFlow'
import { LimitsPage } from '@/pages/LimitsPage'
import { EvolutionPage } from '@/pages/EvolutionPage'
import { RoutingPage } from '@/pages/RoutingPage'
import { PoolPage } from '@/pages/PoolPage'
import { MatrixPage } from '@/pages/MatrixPage'
import { WorkerPage } from '@/pages/WorkerPage'
import { useIntegrationStatus } from '@/state/useIntegrationStatus'
import { IntegrationSettings } from '@/pages/IntegrationsPage'
import { CustomApisPage } from '@/pages/CustomApisPage'
import { AccessPage } from '@/pages/AccessPage'
import { SystemPage } from '@/pages/SystemPage'
import { SettingsPage } from '@/pages/SettingsPage'
import { SlidersHorizontal } from 'lucide-react'
import { AccountPage } from '@/pages/AccountPage'
import { ModelsPage } from '@/pages/ModelsPage'
import { OrchestrationPage } from '@/pages/OrchestrationPage'
import { ApiKeysPage } from '@/pages/ApiKeysPage'

interface NavItem {
  id: PageId
  icon: LucideIcon
}

const NAV: { label: string; items: NavItem[] }[] = [
  {
    label: 'Monitor',
    items: [
      { id: 'overview', icon: LayoutDashboard },
      { id: 'activity', icon: Activity },
      { id: 'live-routing', icon: Route },
      { id: 'limits', icon: Gauge },
      { id: 'evolution', icon: TrendingUp },
    ],
  },
  {
    label: 'Routing',
    items: [
      { id: 'routing', icon: Workflow },
      { id: 'models', icon: Layers },
      { id: 'orchestration', icon: Network },
      { id: 'pool', icon: Network },
      { id: 'matrix', icon: Grid3x3 },
      { id: 'worker', icon: Server },
      { id: 'integrations', icon: PlugZap },
      { id: 'api-keys', icon: KeyRound },
      { id: 'custom', icon: Blocks },
    ],
  },
  {
    label: 'Admin',
    items: [
      { id: 'access', icon: ShieldCheck },
      { id: 'system', icon: KeyRound },
      { id: 'settings', icon: SlidersHorizontal },
    ],
  },
]

const STATS_INTERVAL_MS = 30_000

export default function App() {
  const signedIn = useSession().status === 'signed_in'
  return <SessionDashboard key={signedIn ? 'signed-in' : 'public'} />
}

function SessionDashboard() {
  const session = useSession()
  const [page, go] = useRoute()
  const [refreshedAt, setRefreshedAt] = useState<Date | null>(null)
  const fetchStats = useCallback(async () => {
    const data = await api.stats()
    setRefreshedAt(new Date())
    return data
  }, [])
  const stats = usePolling<StatsResponse>(fetchStats, STATS_INTERVAL_MS, false, undefined, session.status !== 'checking')
  const live = !stats.error && stats.data !== null
  const signedIn = session.status === 'signed_in'

  const needsPassword = signedIn && session.user?.must_change_password === true
  const integrations = useIntegrationStatus(signedIn && !needsPassword)
  const workerVisible = signedIn && !needsPassword && integrations.data?.['claude-code']?.signed_in === true
  const redirectWorker = page === 'worker' && signedIn && !needsPassword && integrations.data !== null && !workerVisible
  useEffect(() => {
    if (redirectWorker) go('integrations', true)
  }, [redirectWorker, go])
  const current = page === 'login' ? (needsPassword ? 'account' : 'overview')
    : needsPassword && requiresAccount(page) ? 'account' : page

  useEffect(() => {
    if (signedIn && page === 'login' && /^#\/?login(?:\?|$)/.test(window.location.hash)) go(current, true)
  }, [signedIn, page, current, go])

  if (session.status === 'checking') {
    return <div className="min-h-svh" role="status" aria-busy="true"><span className="sr-only">Checking session</span></div>
  }

  if (!signedIn && (page === 'login' || requiresAccount(page))) {
    return <LoginPage key={page} stats={stats.data} next={page} />
  }

  return (
    <SidebarProvider>
      <DashboardShell integrations={integrations} workerVisible={workerVisible} current={current} go={go} stats={stats} live={live} refreshedAt={refreshedAt} />
    </SidebarProvider>
  )
}

function DashboardShell({ current, go, stats, live, refreshedAt, integrations, workerVisible }: {
  integrations: ReturnType<typeof useIntegrationStatus>
  workerVisible: boolean
  current: PageId
  go: (page: PageId) => void
  stats: ReturnType<typeof usePolling<StatsResponse>>
  live: boolean
  refreshedAt: Date | null
}) {
  const session = useSession()
  const signedIn = session.status === 'signed_in'
  const needsPassword = session.user?.must_change_password === true
  const { setOpenMobile } = useSidebar()
  const navigate = (next: PageId) => {
    setOpenMobile(false)
    go(next)
  }

  return (
    <>
      <Sidebar collapsible="offcanvas">
        <SidebarHeader className="px-3 pt-4 pb-2">
          <a href="#/overview" onClick={() => setOpenMobile(false)} className="flex items-center gap-2 rounded-md px-2 py-1">
            <Mark />
            <span className="text-[16px] leading-none font-medium tracking-[-0.01em]">Routewise</span>
          </a>
        </SidebarHeader>
        <SidebarContent className="px-1">
          {NAV.map((group) => (
            <SidebarGroup key={group.label} className="pt-4 pb-0">
              <SidebarGroupLabel className="h-6 px-2 text-[12px] font-normal text-muted-foreground">{group.label}</SidebarGroupLabel>
              <SidebarGroupContent>
                <SidebarMenu className="gap-0.5">
                  {group.items.map((item) => {
                    if (item.id === 'worker' && !workerVisible) return null
                    const label = ROUTES[item.id].label
                    const locked = requiresAccount(item.id) && (!signedIn || needsPassword)
                    const lockReason = needsPassword ? 'password change required' : 'sign-in required'
                    const Icon = item.icon
                    return (
                      <SidebarMenuItem key={item.id}>
                        <SidebarMenuButton
                          asChild
                          isActive={current === item.id}
                          className="h-8 gap-2.5 text-[14px] data-[active=true]:font-normal data-[active=true]:shadow-[inset_0_1px_0_rgb(255_255_255/0.06)]"
                        >
                          <a href={`#/${item.id}`} aria-current={current === item.id ? 'page' : undefined}
                            aria-label={locked ? `${label}, ${lockReason}` : undefined}
                            aria-description={item.id === 'orchestration' ? 'Beta' : undefined}
                            onClick={() => setOpenMobile(false)}
                          >
                            <Icon className="size-4 text-muted-foreground" strokeWidth={1.5} />
                            <span className="flex flex-1 items-center gap-2">
                              {label}
                              {item.id === 'orchestration' && <Badge aria-hidden="true" variant="secondary" className="px-1.5 py-0 text-[10px] leading-4">Beta</Badge>}
                            </span>
                            {locked ? <Lock className="size-3.5 text-muted-foreground" strokeWidth={1.5} aria-hidden="true" /> : null}
                          </a>
                        </SidebarMenuButton>
                      </SidebarMenuItem>
                    )
                  })}
                </SidebarMenu>
              </SidebarGroupContent>
            </SidebarGroup>
          ))}
        </SidebarContent>
        <SidebarFooter className="p-3">
          {signedIn && session.user ? (
            <UserMenu email={session.user.email} onAccount={() => navigate('account')} onSignOut={() => void session.signOut()} />
          ) : (
            <Button variant="secondary" className="w-full justify-start" onClick={() => navigate('login')}>
              <LogIn /> Sign in
            </Button>
          )}
        </SidebarFooter>
      </Sidebar>
      {/* min-w-0: wide tables scroll inside their own card, never the whole page. */}
      <SidebarInset className="min-w-0">
        <header className="sticky top-0 z-20 flex h-14 items-center gap-3 border-b bg-background/90 px-4 backdrop-blur sm:px-6">
          <SidebarTrigger className="-ml-2 md:hidden" />
          <span className="font-mono text-[12px] text-muted-foreground">{stats.data?.identity?.hostname ?? ''}</span>
          <div className="ml-auto flex items-center gap-4">
            <StatusDot
              tone={live ? 'live' : 'off'}
              label={live ? `Live · ${refreshedAt ? formatClock(refreshedAt) : ''}` : 'Disconnected'}
            />
          </div>
        </header>
        <main className="mx-auto w-full max-w-[1440px] px-4 pt-6 pb-16 sm:px-6 sm:pt-8 lg:px-8">
          {needsPassword && current !== 'account' ? (
            <Alert className="mb-6 border-warn/30 bg-warn/5">
              <AlertDescription className="flex flex-wrap items-center justify-between gap-3 text-subtle">
                Change your initial password to open protected pages
                <Button size="sm" variant="secondary" onClick={() => go('account')}>
                  Change password
                </Button>
              </AlertDescription>
            </Alert>
          ) : null}
          <div key={current} className="enter">
            {current === 'integrations' ? <IntegrationSettings status={integrations} />
              : current === 'worker' && !integrations.data && integrations.error ? (
                <Alert>
                  <AlertDescription>Could not check Claude Code connection.</AlertDescription>
                  <Button disabled={integrations.pending} onClick={() => void integrations.refresh()}>Retry</Button>
                </Alert>
              ) : current === 'worker' && !workerVisible ? <span role="status">Checking Claude Code connection</span>
              : <Page id={current} stats={stats} />}
          </div>
        </main>
      </SidebarInset>
    </>
  )
}

function Page({ id, stats }: { id: PageId; stats: ReturnType<typeof usePolling<StatsResponse>> }) {
  switch (id) {
    case 'activity':
      return <ActivityPage />
    case 'live-routing':
      return <LiveRoutingPage />
    case 'limits':
      return <LimitsPage />
    case 'evolution':
      return <EvolutionPage />
    case 'routing':
      return <RoutingPage />
    case 'models':
      return <ModelsPage />
    case 'orchestration':
      return <OrchestrationPage />
    case 'pool':
      return <PoolPage />
    case 'matrix':
      return <MatrixPage />
    case 'worker':
      return <WorkerPage />
    case 'api-keys':
      return <ApiKeysPage />
    case 'custom':
      return <CustomApisPage />
    case 'access':
      return <AccessPage />
    case 'system':
      return <SystemPage />
    case 'settings':
      return <SettingsPage />
    case 'account':
      return <AccountPage />
    default:
      return <OverviewPage stats={stats} />
  }
}

function UserMenu({ email, onAccount, onSignOut }: { email: string; onAccount: () => void; onSignOut: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          className="flex w-full items-center gap-2.5 rounded-lg px-2 py-2 text-left transition-colors hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          <span aria-hidden="true" className="flex size-7 shrink-0 items-center justify-center rounded-md bg-secondary text-[12px] font-medium uppercase">
            {email.slice(0, 1)}
          </span>
          <span className="min-w-0 flex-1 truncate text-[13px]">{email}</span>
          <ChevronsUpDown className="size-4 text-muted-foreground" strokeWidth={1.5} />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" className="w-60">
        <DropdownMenuLabel className="truncate font-normal text-muted-foreground">{email}</DropdownMenuLabel>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={onAccount}>
          <UserRound strokeWidth={1.5} /> Change password
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={onSignOut}>
          <LogOut strokeWidth={1.5} /> Sign out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
