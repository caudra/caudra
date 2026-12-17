import { Fragment, useEffect, useState, type ReactNode } from "react"
import { cn } from "cn"
import { GlobeIcon, LogInIcon, LogOutIcon, PencilIcon, PlusIcon, RefreshCwIcon, TerminalIcon, Trash2Icon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Switch } from "#web/components/ui/switch"
import { ServerForm } from "#web/mcp-servers/server-form"
import type { McpSignIn, NodeMcp } from "@/headless/use-mcp-servers"
import type { McpServer } from "@/mcp-servers/api"
import { commandSummary, DEFAULT_TIMEOUT_MS, type ServerTarget } from "@/mcp-servers/form"
import {
  ADD_SERVER,
  EDIT,
  liveSummary,
  liveText,
  OFF,
  RECONNECT,
  REMOVE,
  RETRY_CLEANUP,
  sendsHeaders,
  setsVariables,
  SIGN_IN,
  SIGN_OUT,
  SIGNED_IN,
  signInOnMachine,
  signInStayed,
  switchLabel,
  timeoutText,
  TRANSPORT_LABELS,
} from "@/mcp-servers/text"

export const LOADING_MCP = "Loading MCP servers…"
export const removeTitle = (name: string) => `Remove ${name}?`
export const REMOVE_DETAIL = "The node deletes it from its global mcp.toml and signs it out. Running sessions stop it."
export const actionsFor = (name: string) => `${name} actions`
export const signedInAt = (issuer: string) => `Signed in at ${issuer}`
const AUTHORIZATION = "authorization"
export const ICONS = { stdio: TerminalIcon, http: GlobeIcon } as const

const hasAuthorization = (server: McpServer) => server.headers.some((header) => header.name.toLowerCase() === AUTHORIZATION)
/** Whether the server signs in at all: a remote one with no Authorization header of its own. */
const signsIn = (server: McpServer) => server.transport === "http" && !hasAuthorization(server)
/** Whether it signs in from here, which one whose URL reads a reference does only on its machine. */
const signsInHere = (server: McpServer) => signsIn(server) && !server.url_reference
/** Whether a sign-in is what the server waits for: a session asks for one, or it names a client and holds no tokens. */
const waitsForSignIn = (server: McpServer, mcp: NodeMcp) =>
  mcp.canAuth && server.enabled && signsIn(server) && server.sign_in?.signed_in !== true && ((server.live.needs_auth ?? 0) > 0 || server.oauth !== undefined)
/** Whether the card shows a Sign in button of its own. */
export const asksSignIn = (server: McpServer, mcp: NodeMcp) => waitsForSignIn(server, mcp) && !server.url_reference
/** Whether the card says to sign in on the server's machine instead. */
export const asksSignInOnMachine = (server: McpServer, mcp: NodeMcp) => waitsForSignIn(server, mcp) && server.url_reference === true

export function LivePill({ live }: { live: McpServer["live"] }) {
  const summary = liveSummary(live)
  return summary && <StatusPill size="sm" tone={summary.tone} label={summary.label} data-testid="mcp-live" />
}

export function Target({ command, url }: { command?: readonly string[]; url?: string }) {
  if (command) return <span className="font-mono break-all" data-testid="mcp-command">{commandSummary(command)}</span>
  return url ? <span className="font-mono break-all" data-testid="mcp-url-shown">{url}</span> : null
}

interface ServerCardProps {
  server: McpServer
  mcp: NodeMcp
  signIn: McpSignIn
  edit: () => void
  remove: () => void
  /** Turns the server on or off, which a page may first confirm. */
  turn?: (enabled: boolean) => void
  /** More statuses after the card's own. */
  pills?: ReactNode
  headerActions?: (toggle: ReactNode, signIn: ReactNode, menu: ReactNode) => ReactNode
  /** Whether to show Signed in, when the page knows better than the node's list. */
  showSignedIn?: boolean
  /** The URL to show, when the page knows it as written better than the node's list. */
  shownUrl?: string
  /** What the switch is called beside it and to a screen reader, when it says more than that the server is on. */
  switchText?: { shown: string; label: string }
  /** The pill a server turned off shows. */
  offLabel?: string
  testId?: string
  children?: ReactNode
}

/** One of a node's own servers: what it runs and where sessions stand with it, a switch that turns it on or off, and a
 * menu of the rest. */
export function ServerCard({ server, mcp, signIn, edit, remove, turn = (enabled) => void mcp.toggle(server.name, enabled), pills, headerActions, showSignedIn, shownUrl, switchText, offLabel = OFF, testId = "mcp-server", children }: ServerCardProps) {
  const signedIn = server.sign_in?.signed_in === true
  const start = () => void signIn.start(server.name)
  const actions: RowAction[] = [
    ...(mcp.canWrite
      ? [
          { label: EDIT, icon: PencilIcon, onSelect: edit, testId: "mcp-edit" },
          ...(server.enabled ? [{ label: RECONNECT, icon: RefreshCwIcon, onSelect: () => void mcp.reconnect(server.name), disabled: mcp.busy, testId: "mcp-reconnect" }] : []),
        ]
      : []),
    ...(mcp.canAuth && signsInHere(server) && !signedIn ? [{ label: SIGN_IN, icon: LogInIcon, onSelect: start, disabled: signIn.busy, movesFocus: true, testId: "mcp-sign-in-menu" }] : []),
    ...(mcp.canAuth && signedIn ? [{ label: SIGN_OUT, icon: LogOutIcon, onSelect: () => void mcp.signOut(server.name), disabled: mcp.busy, testId: "mcp-sign-out" }] : []),
    ...(mcp.canWrite ? [{ label: REMOVE, icon: Trash2Icon, onSelect: remove, destructive: true, movesFocus: true, testId: "mcp-remove" }] : []),
  ]
  const toggle = mcp.canWrite && (
    <label className="mx-2 flex items-center gap-2 text-xs text-muted-foreground">
      {switchText?.shown}
      <Switch checked={server.enabled} disabled={mcp.busy} onCheckedChange={turn} aria-label={switchText?.label ?? switchLabel(server.name)} data-testid="mcp-switch" />
    </label>
  )
  const menu = actions.length > 0 && <RowMenu label={actionsFor(server.name)} actions={actions} testId="mcp-menu" />
  const login = asksSignIn(server, mcp) && (
    <Button size="sm" variant="outline" className={cn("pointer-coarse:min-h-11", !headerActions && "mt-2 self-end")} disabled={signIn.busy} onClick={start} data-testid="mcp-sign-in"><LogInIcon />{SIGN_IN}</Button>
  )
  const allPills = (
    <>
      <StatusPill size="sm" label={TRANSPORT_LABELS[server.transport]} />
      {!server.enabled && <StatusPill size="sm" label={offLabel} data-testid="mcp-off" />}
      {server.enabled && <LivePill live={server.live} />}
      {(showSignedIn ?? signedIn) && <StatusPill size="sm" tone="ok" label={SIGNED_IN} data-testid="mcp-signed-in" />}
      {pills}
      {headerActions?.(toggle, login, menu)}
    </>
  )
  const meta = (
    <>
      <Target command={server.command} url={shownUrl ?? server.url} />
      {server.environment.length > 0 && <span>· {setsVariables(server.environment.map((entry) => entry.name))}</span>}
      {server.headers.length > 0 && <span>· {sendsHeaders(server.headers.map((entry) => entry.name))}</span>}
      {server.timeout !== DEFAULT_TIMEOUT_MS && <span>· {timeoutText(server.timeout)}</span>}
      {signedIn && server.sign_in?.issuer && <span className="break-all">· {signedInAt(server.sign_in.issuer)}</span>}
    </>
  )
  return (
    <ListCard
      icon={ICONS[server.transport]}
      title={server.name}
      pills={allPills}
      meta={meta}
      aside={!headerActions && toggle}
      menu={!headerActions && menu}
      data-testid={testId}
      data-server={server.name}
    >
      {server.enabled && <p className="mt-1 text-xs text-muted-foreground" data-testid="mcp-live-text">{liveText(server.live)}</p>}
      {!headerActions && login}
      {asksSignInOnMachine(server, mcp) && <p className="mt-1 text-xs text-muted-foreground" data-testid="mcp-sign-in-on-machine">{signInOnMachine(server.name)}</p>}
      {children}
    </ListCard>
  )
}

/** Which server the form edits, if any, and which one waits for its removal to be confirmed. A form for a server the
 * list no longer holds closes. */
export function useServerEditor(servers: readonly McpServer[]) {
  const [editing, setEditing] = useState<ServerTarget | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const taken = servers.map((server) => server.name)
  const gone = editing?.kind === "edit" && !taken.includes(editing.server.name)
  useEffect(() => {
    if (gone) setEditing(null)
  }, [gone])
  return { editing, setEditing, removing, setRemoving, taken }
}

export type ServerEditor = ReturnType<typeof useServerEditor>

export function AddServer({ editor, mcp, className, testId = "mcp-add" }: { editor: ServerEditor; mcp: NodeMcp; className?: string; testId?: string }) {
  if (!mcp.canWrite) return null
  return (
    <Button size="sm" className={cn("pointer-coarse:min-h-11", className)} disabled={mcp.busy || editor.editing !== null} onClick={() => editor.setEditing({ kind: "new" })} data-testid={testId}>
      <PlusIcon />
      {ADD_SERVER}
    </Button>
  )
}

export interface CardActions {
  server: McpServer
  edit: () => void
  remove: () => void
}

/** A node's own servers as cards, each edited in place, the form that adds one, and the confirmation that removes one. */
export function ServerList({ servers, mcp, editor, card, empty, removeDetail = REMOVE_DETAIL }: { servers: McpServer[]; mcp: NodeMcp; editor: ServerEditor; card: (actions: CardActions) => ReactNode; empty: ReactNode; removeDetail?: string }) {
  const { editing, setEditing, removing, setRemoving, taken } = editor
  const form = (target: ServerTarget) => <ServerForm key={target.kind === "edit" ? target.server.name : ""} target={target} mcp={mcp} taken={taken} done={() => setEditing(null)} />
  return (
    <>
      {editing?.kind === "new" && form(editing)}
      {servers.length === 0 && editing === null && empty}
      {servers.length > 0 && (
        <ul className="flex flex-col gap-2">
          {servers.map((server) =>
            editing?.kind === "edit" && editing.server.name === server.name ? (
              <li key={server.name}>{form(editing)}</li>
            ) : (
              <Fragment key={server.name}>{card({ server, edit: () => setEditing({ kind: "edit", server }), remove: () => setRemoving(server.name) })}</Fragment>
            ),
          )}
        </ul>
      )}
      <ConfirmAction
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={removeTitle(removing ?? "")}
        detail={removeDetail}
        confirm={REMOVE}
        onConfirm={() => { if (removing !== null) void mcp.remove(removing) }}
        testId="mcp-remove-confirm"
      />
    </>
  )
}

/** What the page says of the last change, a removal that kept its sign-in, and a refused sign-in. */
export function McpNotices({ mcp, signIn }: { mcp: NodeMcp; signIn: McpSignIn }) {
  return (
    <>
      {mcp.notice && <Notice tone="info" role="status" data-testid="mcp-notice">{mcp.notice}</Notice>}
      {mcp.failure && <Notice tone="danger" role="alert" data-testid="mcp-failed">{mcp.failure}</Notice>}
      {mcp.cleanup !== null && (
        <Notice
          tone="warning"
          role="alert"
          action={<Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={mcp.busy} onClick={() => void mcp.finishCleanup()} data-testid="mcp-retry-cleanup">{RETRY_CLEANUP}</Button>}
          data-testid="mcp-cleanup"
        >
          {signInStayed(mcp.cleanup)}
        </Notice>
      )}
      {signIn.failure && <Notice tone="danger" role="alert" data-testid="mcp-sign-in-refused">{signIn.failure}</Notice>}
    </>
  )
}
