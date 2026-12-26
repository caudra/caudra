import { CirclePauseIcon, CpuIcon, PlayIcon, RotateCwIcon } from "lucide-react"
import { useEffect, useState } from "react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { useBulkHostActions } from "@/headless/session-host"
import { useOpenSession } from "#web/router"
import { ForceHost } from "#web/session-hosts/force-host"
import {
  forcedHostAction,
  hostActions,
  hostDetails,
  hostLabel,
  HOST_ACTIONS,
  HOST_DONE,
  NO_HOSTS_ACTED,
  NO_SESSION_HOSTS,
  OLDER_BUILD,
  olderBuild,
  RESTART_IDLE,
  serverBuild,
  SESSION_HOSTS,
  SESSION_HOSTS_DETAIL,
  SESSION_HOSTS_FAILED,
  SESSION_HOSTS_OFF,
  STOP_IDLE,
  type ForcedHostAction,
  type HostAction,
  type HostResult,
  type SessionHost,
  type SessionHosts,
} from "@/sessions/hosts"
import { useApp, type AppState } from "@/store"

const RUNNING_ACTIONS = ["stop", "restart"] as const
const RESTING_ACTIONS = ["start"] as const
const ICONS = { start: PlayIcon, stop: CirclePauseIcon, restart: RotateCwIcon }

function sessionName(state: AppState, sessionId: string): string {
  return state.known[sessionId]?.title || state.sessions[sessionId]?.title || sessionId
}

function HostRow({ listing, host, acting, act }: { listing: SessionHosts; host: SessionHost; acting: boolean; act: (action: HostAction, force?: boolean) => void }) {
  const name = useApp((state) => sessionName(state, host.session))
  const openSession = useOpenSession()
  const allowed = hostActions(host)
  const [forcing, setForcing] = useState<ForcedHostAction | null>(null)
  const ask = (action: HostAction) => {
    const forced = forcedHostAction(host, action)
    if (forced === null) act(action)
    else setForcing(forced)
  }
  return (
    <>
      <ListCard
        icon={CpuIcon}
        title={name}
        onOpen={() => openSession(host.session)}
        wholeCard
        data-testid="session-host"
        data-session-id={host.session}
        data-state={host.state}
        pills={
          <>
            <StatusPill size="sm" tone={host.state !== "running" ? "muted" : host.busy ? "busy" : "ok"} label={hostLabel(host)} />
            {olderBuild(listing, host) && <StatusPill size="sm" tone="warn" label={OLDER_BUILD} data-testid="older-build" />}
          </>
        }
        meta={hostDetails(host)}
        aside={(host.state === "running" ? RUNNING_ACTIONS : RESTING_ACTIONS).map((action) => {
          const Icon = ICONS[action]
          return (
            <Button key={action} size="sm" variant="outline" className="disabled:pointer-events-auto disabled:cursor-not-allowed pointer-coarse:min-h-11" disabled={acting || !allowed[action]} onClick={() => ask(action)} data-testid={`host-${action}`}>
              <Icon aria-hidden data-icon="inline-start" />
              {HOST_ACTIONS[action]}
            </Button>
          )
        })}
      />
      {forcing && <ForceHost action={forcing} force={() => act(forcing, true)} close={() => setForcing(null)} />}
    </>
  )
}

function ResultLine({ result }: { result: HostResult }) {
  const name = useApp((state) => sessionName(state, result.session))
  return (
    <li data-session-id={result.session} data-failed={result.error !== undefined}>
      <span className="font-medium">{name}</span>: {result.error ?? HOST_DONE}
    </li>
  )
}

function Results({ results }: { results: HostResult[] }) {
  const failed = results.some((result) => result.error !== undefined)
  return (
    <Notice tone={failed ? "warning" : "info"} role="status" data-testid="host-results">
      {results.length === 0 ? NO_HOSTS_ACTED : (
        <ul className="flex flex-col gap-1">
          {results.map((result) => <ResultLine key={result.session} result={result} />)}
        </ul>
      )}
    </Notice>
  )
}

/** Every session host the server runs, the build each runs, and actions on one host or every idle one. */
export function SessionHostsPage() {
  const listing = useApp((state) => state.sessionHosts)
  const error = useApp((state) => state.sessionHostsError)
  const refresh = useApp((state) => state.refreshSessionHosts)
  const known = useApp((state) => state.known)
  const learn = useApp((state) => state.learnSessions)
  const bulk = useBulkHostActions()
  const acting = bulk.acting !== null
  useEffect(() => {
    void refresh()
  }, [refresh])
  useEffect(() => {
    const unnamed = listing?.hosts.filter((host) => known[host.session] === undefined).map((host) => host.session) ?? []
    if (unnamed.length > 0) void learn(unnamed)
  }, [listing, known, learn])
  const running = listing?.hosts.some((host) => host.state === "running") ?? false
  return (
    <div className="flex flex-col gap-4" data-testid="session-hosts">
      <PageHeader
        title={SESSION_HOSTS}
        description={SESSION_HOSTS_DETAIL}
        actions={
          <>
            <RefreshButton refresh={() => void refresh()} busy={acting} testId="session-hosts-refresh" />
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={acting || !running} onClick={() => void bulk.act({ action: "restart", idle: true })} data-testid="restart-idle-hosts">
              <RotateCwIcon aria-hidden data-icon="inline-start" />
              {RESTART_IDLE}
            </Button>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={acting || !running} onClick={() => void bulk.act({ action: "stop", idle: true })} data-testid="stop-idle-hosts">
              <CirclePauseIcon aria-hidden data-icon="inline-start" />
              {STOP_IDLE}
            </Button>
          </>
        }
      />
      {listing !== null && <p className="text-xs text-muted-foreground" data-testid="server-build">{serverBuild(listing)}</p>}
      {listing?.enabled === false && <Notice tone="info" role="status" data-testid="session-hosts-off">{SESSION_HOSTS_OFF}</Notice>}
      {error !== null && <Notice tone="danger" role="alert">{`${SESSION_HOSTS_FAILED} ${error}`}</Notice>}
      {bulk.error !== null && <Notice tone="danger" role="alert" data-testid="host-action-failed">{bulk.error}</Notice>}
      {bulk.results !== null && <Results results={bulk.results} />}
      {listing?.hosts.length === 0 && <EmptyState icon={CpuIcon}>{NO_SESSION_HOSTS}</EmptyState>}
      {listing !== null && listing.hosts.length > 0 && (
        <ul className="flex flex-col gap-2">
          {listing.hosts.map((host) => (
            <HostRow key={host.session} listing={listing} host={host} acting={acting} act={(action, force) => void bulk.act({ action, session: host.session, force })} />
          ))}
        </ul>
      )}
    </div>
  )
}
