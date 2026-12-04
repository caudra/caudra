import { useEffect, useId, useState } from "react"
import { Link } from "@tanstack/react-router"
import { GlobeIcon, LockIcon, LogInIcon, LogOutIcon, PencilIcon, PlusIcon, PowerIcon, PowerOffIcon, RefreshCwIcon, ServerCogIcon, TerminalIcon, Trash2Icon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { HelpButton } from "#web/docs/help-button"
import { ServerForm } from "#web/mcp-servers/server-form"
import { McpSignInDialog } from "#web/mcp-servers/sign-in-dialog"
import { useMcpSignIn, useNodeMcp, type McpSignIn, type NodeMcp } from "@/headless/use-mcp-servers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Lent, McpProject, McpServer, ProjectServer } from "@/mcp-servers/api"
import { commandSummary, DEFAULT_TIMEOUT_MS, type ServerTarget } from "@/mcp-servers/form"
import {
  ADD,
  EDIT,
  FROM_HUB,
  LENT_DETAIL,
  LENT_SERVERS,
  lentRefused,
  liveSummary,
  liveText,
  MANAGE_ON_HUB,
  MCP_DETAIL,
  OFF,
  PROJECT_DETAIL,
  PROJECT_PROBLEMS,
  PROJECT_SERVERS,
  projectsOmitted,
  RECONNECT,
  REMOVE,
  replacedByHub,
  RETRY_CLEANUP,
  signInStayed,
  sendsHeaders,
  setsVariables,
  SIGN_IN,
  SIGN_OUT,
  SIGNED_IN,
  timeoutText,
  TRANSPORT_LABELS,
  TRUST_LABELS,
  TURN_OFF,
  TURN_ON,
} from "@/mcp-servers/text"

export const LOADING_MCP = "Loading MCP servers…"
export const MCP_UNSUPPORTED = "This node runs a Caudra that does not serve its MCP servers to this page. Update it to manage them here."
export const OWN_SERVERS = "This node's servers"
export const NO_SERVERS = "No MCP servers yet. Add a remote one by its URL, or a command the node runs."
export const removeTitle = (name: string) => `Remove ${name}?`
export const REMOVE_DETAIL = "The node deletes it from its global mcp.toml and signs it out. Running sessions stop it."
export const actionsFor = (name: string) => `${name} actions`
export const signedInAt = (issuer: string) => `Signed in at ${issuer}`
const AUTHORIZATION = "authorization"
const ICONS = { stdio: TerminalIcon, http: GlobeIcon } as const

const hasAuthorization = (server: McpServer) => server.headers.some((header) => header.name.toLowerCase() === AUTHORIZATION)
/** Whether the server can sign in from here: a remote one with no Authorization header of its own. */
const signsIn = (server: McpServer) => server.transport === "http" && !hasAuthorization(server)
/** Whether a sign-in is what the server waits for: a session asks for one, or it names a client and holds no tokens. */
const waitsForSignIn = (server: McpServer) => signsIn(server) && server.sign_in?.signed_in !== true && ((server.live.needs_auth ?? 0) > 0 || server.oauth !== undefined)

function LivePill({ live }: { live: McpServer["live"] }) {
  const summary = liveSummary(live)
  return summary && <StatusPill size="sm" tone={summary.tone} label={summary.label} data-testid="mcp-live" />
}

function Target({ command, url }: { command?: readonly string[]; url?: string }) {
  if (command) return <span className="font-mono break-all" data-testid="mcp-command">{commandSummary(command)}</span>
  return url ? <span className="font-mono break-all" data-testid="mcp-url-shown">{url}</span> : null
}

function ServerCard({ server, mcp, signIn, edit, remove }: { server: McpServer; mcp: NodeMcp; signIn: McpSignIn; edit: () => void; remove: () => void }) {
  const signedIn = server.sign_in?.signed_in === true
  const start = () => void signIn.start(server.name)
  const actions: RowAction[] = [
    ...(mcp.canWrite
      ? [
          { label: EDIT, icon: PencilIcon, onSelect: edit, testId: "mcp-edit" },
          server.enabled
            ? { label: TURN_OFF, icon: PowerOffIcon, onSelect: () => void mcp.toggle(server.name, false), disabled: mcp.busy, testId: "mcp-turn-off" }
            : { label: TURN_ON, icon: PowerIcon, onSelect: () => void mcp.toggle(server.name, true), disabled: mcp.busy, testId: "mcp-turn-on" },
          ...(server.enabled ? [{ label: RECONNECT, icon: RefreshCwIcon, onSelect: () => void mcp.reconnect(server.name), disabled: mcp.busy, testId: "mcp-reconnect" }] : []),
        ]
      : []),
    ...(mcp.canAuth && signsIn(server) && !signedIn ? [{ label: SIGN_IN, icon: LogInIcon, onSelect: start, disabled: signIn.busy, movesFocus: true, testId: "mcp-sign-in-menu" }] : []),
    ...(mcp.canAuth && signedIn ? [{ label: SIGN_OUT, icon: LogOutIcon, onSelect: () => void mcp.signOut(server.name), disabled: mcp.busy, testId: "mcp-sign-out" }] : []),
    ...(mcp.canWrite ? [{ label: REMOVE, icon: Trash2Icon, onSelect: remove, destructive: true, movesFocus: true, testId: "mcp-remove" }] : []),
  ]
  const pills = (
    <>
      <StatusPill size="sm" label={TRANSPORT_LABELS[server.transport]} />
      {!server.enabled && <StatusPill size="sm" label={OFF} data-testid="mcp-off" />}
      {server.enabled && <LivePill live={server.live} />}
      {signedIn && <StatusPill size="sm" tone="ok" label={SIGNED_IN} data-testid="mcp-signed-in" />}
    </>
  )
  const meta = (
    <>
      <Target command={server.command} url={server.url} />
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
      pills={pills}
      meta={meta}
      menu={actions.length > 0 && <RowMenu label={actionsFor(server.name)} actions={actions} testId="mcp-menu" />}
      data-testid="mcp-server"
      data-server={server.name}
    >
      {server.enabled && <p className="mt-1 text-xs text-muted-foreground" data-testid="mcp-live-text">{liveText(server.live)}</p>}
      {mcp.canAuth && server.enabled && waitsForSignIn(server) && (
        <Button size="sm" variant="outline" className="mt-2 self-start pointer-coarse:min-h-11" disabled={signIn.busy} onClick={start} data-testid="mcp-sign-in">{SIGN_IN}</Button>
      )}
    </ListCard>
  )
}

/** The node's own servers: a card for each, edited in place, and a form to add one. */
function OwnServers({ servers, mcp, signIn }: { servers: McpServer[]; mcp: NodeMcp; signIn: McpSignIn }) {
  const heading = useId()
  const [editing, setEditing] = useState<ServerTarget | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const taken = servers.map((server) => server.name)
  const gone = editing?.kind === "edit" && !taken.includes(editing.server.name)
  useEffect(() => {
    if (gone) setEditing(null)
  }, [gone])
  const form = (target: ServerTarget) => <ServerForm key={target.kind === "edit" ? target.server.name : ""} target={target} mcp={mcp} taken={taken} done={() => setEditing(null)} />
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="mcp-own">
      <Sticky className="-mx-4 -my-1 flex flex-wrap items-center gap-x-2 gap-y-1 px-4 py-1" data-testid="mcp-own-header">
        <div className="flex items-center gap-1">
          <h2 id={heading} className="font-medium">{OWN_SERVERS}</h2>
          <HelpButton topic="node-mcp" label={OWN_SERVERS} className="pointer-coarse:size-11" />
        </div>
        {mcp.canWrite && (
          <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" disabled={editing !== null} onClick={() => setEditing({ kind: "new" })} data-testid="mcp-add">
            <PlusIcon />
            {ADD}
          </Button>
        )}
      </Sticky>
      {editing?.kind === "new" && form(editing)}
      {servers.length === 0 && editing === null && <EmptyState icon={ServerCogIcon} data-testid="mcp-empty">{NO_SERVERS}</EmptyState>}
      {servers.length > 0 && (
        <ul className="flex flex-col gap-2">
          {servers.map((server) =>
            editing?.kind === "edit" && editing.server.name === server.name ? (
              <li key={server.name}>{form(editing)}</li>
            ) : (
              <ServerCard key={server.name} server={server} mcp={mcp} signIn={signIn} edit={() => setEditing({ kind: "edit", server })} remove={() => setRemoving(server.name)} />
            ),
          )}
        </ul>
      )}
      <ConfirmAction
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={removeTitle(removing ?? "")}
        detail={REMOVE_DETAIL}
        confirm={REMOVE}
        onConfirm={() => { if (removing !== null) void mcp.remove(removing) }}
        testId="mcp-remove-confirm"
      />
    </section>
  )
}

/** The servers the managing hub lends, locked here, and those the node refused. */
function LentServers({ lent }: { lent: Lent }) {
  const heading = useId()
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="mcp-lent">
      <h2 id={heading} className="font-medium">{LENT_SERVERS}</h2>
      <p className="text-sm text-muted-foreground">{LENT_DETAIL}</p>
      {lent.refused.map((refused) => <Notice key={refused.name} tone="warning" data-testid="mcp-lent-refused">{lentRefused(refused.name, refused.code)}</Notice>)}
      {lent.servers.length > 0 && (
        <ul className="flex flex-col gap-2">
          {lent.servers.map((server) => (
            <ListCard
              key={server.name}
              icon={GlobeIcon}
              title={server.name}
              pills={<><StatusPill size="sm" icon={LockIcon} label={FROM_HUB} /><LivePill live={server.live} /></>}
              meta={<><Target url={server.url} />{server.timeout !== DEFAULT_TIMEOUT_MS && <span>· {timeoutText(server.timeout)}</span>}</>}
              data-testid="mcp-lent-server"
              data-server={server.name}
            >
              <p className="mt-1 text-xs text-muted-foreground">{liveText(server.live)}</p>
            </ListCard>
          ))}
        </ul>
      )}
    </section>
  )
}

function ProjectServerCard({ server }: { server: ProjectServer }) {
  const trust = TRUST_LABELS[server.trust]
  const pills = (
    <>
      <StatusPill size="sm" label={TRANSPORT_LABELS[server.transport]} />
      {!server.enabled && <StatusPill size="sm" label={OFF} />}
      <StatusPill size="sm" tone={trust.tone} label={trust.label} title={trust.detail} data-testid="mcp-trust" />
    </>
  )
  const meta = (
    <>
      <Target command={server.command} url={server.url} />
      {server.environment.length > 0 && <span>· {setsVariables(server.environment)}</span>}
      {server.headers.length > 0 && <span>· {sendsHeaders(server.headers)}</span>}
    </>
  )
  return (
    <ListCard icon={ICONS[server.transport]} title={server.name} pills={pills} meta={meta} data-testid="mcp-project-server" data-server={server.name}>
      <p className="mt-1 text-xs text-muted-foreground">{trust.detail}</p>
      {server.replaced_by_hub && <Notice tone="warning" data-testid="mcp-replaced-by-hub">{replacedByHub(server.name)}</Notice>}
    </ListCard>
  )
}

function ProjectServers({ projects, omitted }: { projects: McpProject[]; omitted: number }) {
  const heading = useId()
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="mcp-projects">
      <div className="flex items-center gap-1">
        <h2 id={heading} className="font-medium">{PROJECT_SERVERS}</h2>
        <HelpButton topic="mcp-project-trust" label={PROJECT_SERVERS} className="pointer-coarse:size-11" />
      </div>
      <p className="text-sm text-muted-foreground">{PROJECT_DETAIL}</p>
      {projects.map((project) => (
        <section key={project.root} aria-label={project.root} className="flex flex-col gap-2" data-testid="mcp-project">
          <h3 className="font-mono text-xs break-all text-muted-foreground">{project.root}</h3>
          {project.problem && <Notice tone="warning">{PROJECT_PROBLEMS[project.problem]}</Notice>}
          <ul className="flex flex-col gap-2">
            {project.servers.map((server) => <ProjectServerCard key={server.name} server={server} />)}
          </ul>
        </section>
      ))}
      {omitted > 0 && <p className="text-xs text-muted-foreground">{projectsOmitted(omitted)}</p>}
    </section>
  )
}

/** A node's MCP servers: its own, which this page changes and signs in to, those its managing hub lends, and those of
 * its projects, which only the node changes. */
export function McpServersPage({ node }: { node: NodeId }) {
  const mcp = useNodeMcp(node)
  const signIn = useMcpSignIn(node, mcp.signedIn)
  const { view } = mcp
  return (
    <section aria-label="MCP servers" className="flex flex-col gap-6" data-testid="node-mcp">
      <p className="text-sm text-muted-foreground">{MCP_DETAIL}</p>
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
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_MCP}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="mcp-unsupported">{MCP_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="mcp-unreadable">{view.message}</Notice>}
      {view.state === "ready" && (
        <>
          <OwnServers servers={view.reply.servers} mcp={mcp} signIn={signIn} />
          {view.reply.lent && <LentServers lent={view.reply.lent} />}
          {node !== SELF_NODE && (
            <p className="text-sm text-muted-foreground">
              <Link to="/hub/mcp" className="text-primary underline-offset-2 hover:underline" data-testid="mcp-manage-on-hub">{MANAGE_ON_HUB}</Link>
            </p>
          )}
          {view.reply.projects.length > 0 && <ProjectServers projects={view.reply.projects} omitted={view.reply.projects_omitted} />}
        </>
      )}
      <McpSignInDialog signIn={signIn} />
    </section>
  )
}
