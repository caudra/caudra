import { useId } from "react"
import { Link } from "@tanstack/react-router"
import { GlobeIcon, LockIcon, ServerCogIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton, ResourceHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { HelpButton } from "#web/docs/help-button"
import { AddServer, ICONS, LivePill, LOADING_MCP, McpNotices, ServerCard, ServerList, Target, useServerEditor } from "#web/mcp-servers/server-list"
import { McpSignInDialog } from "#web/mcp-servers/sign-in-dialog"
import { useMcpSignIn, useNodeMcp, type McpSignIn, type NodeMcp } from "@/headless/use-mcp-servers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Lent, McpProject, McpServer, ProjectServer } from "@/mcp-servers/api"
import { DEFAULT_TIMEOUT_MS } from "@/mcp-servers/form"
import {
  FROM_HUB,
  LEND_ON_HUB,
  LENT_DETAIL,
  LENT_SERVERS,
  lentRefused,
  liveText,
  MANAGE_ON_HUB,
  MCP_DETAIL,
  OFF,
  PROJECT_DETAIL,
  PROJECT_PROBLEMS,
  PROJECT_SERVERS,
  projectsOmitted,
  READ_ONLY_MCP,
  replacedByHub,
  sendsHeaders,
  setsVariables,
  timeoutText,
  TRANSPORT_LABELS,
  TRUST_LABELS,
  URL_HIDDEN_BY_HUB,
} from "@/mcp-servers/text"

export const MCP_UNSUPPORTED = "This node runs a Caudra that does not serve its MCP servers to this page. Update it to manage them here."
export const OWN_SERVERS = "This node's servers"
export const NO_SERVERS = "No MCP servers yet. Add a remote one by its URL, or a command the node runs."

/** The node's own servers under a header that adds one. */
function OwnServers({ servers, mcp, signIn }: { servers: McpServer[]; mcp: NodeMcp; signIn: McpSignIn }) {
  const heading = useId()
  const editor = useServerEditor(servers)
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="mcp-own">
      <Sticky className="-mx-4 -my-1 flex flex-wrap items-center gap-x-2 gap-y-1 px-4 py-1" data-testid="mcp-own-header">
        <div className="flex items-center gap-1">
          <h2 id={heading} className="font-medium">{OWN_SERVERS}</h2>
          <HelpButton topic="node-mcp" label={OWN_SERVERS} className="pointer-coarse:size-11" />
        </div>
        <AddServer editor={editor} mcp={mcp} className="ml-auto" />
      </Sticky>
      {!mcp.canWrite && <Notice tone="info" data-testid="mcp-read-only">{READ_ONLY_MCP}</Notice>}
      <ServerList
        servers={servers}
        mcp={mcp}
        editor={editor}
        card={(actions) => <ServerCard {...actions} mcp={mcp} signIn={signIn} />}
        empty={<EmptyState icon={ServerCogIcon} action={<AddServer editor={editor} mcp={mcp} testId="mcp-add-empty" />} data-testid="mcp-empty">{NO_SERVERS}</EmptyState>}
      />
    </section>
  )
}

/** The servers the managing hub lends, locked here, and those the node refused. */
function LentServers({ lent }: { lent: Lent }) {
  const heading = useId()
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="mcp-lent">
      <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1">
        <h2 id={heading} className="font-medium">{LENT_SERVERS}</h2>
      </Sticky>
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
              meta={<>{server.url === undefined ? <span data-testid="mcp-url-hidden">{URL_HIDDEN_BY_HUB}</span> : <Target url={server.url} />}{server.timeout !== DEFAULT_TIMEOUT_MS && <span>· {timeoutText(server.timeout)}</span>}</>}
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
      <StickyStack
        className="-mx-4 -mt-1 -mb-1.25 flex items-center gap-1 px-4 py-1"
        header={
          <>
            <h2 id={heading} className="font-medium">{PROJECT_SERVERS}</h2>
            <HelpButton topic="mcp-project-trust" label={PROJECT_SERVERS} className="pointer-coarse:size-11" />
          </>
        }
      >
        <p className="text-sm text-muted-foreground">{PROJECT_DETAIL}</p>
        {projects.map((project) => (
          <section key={project.root} aria-label={project.root} className="flex flex-col gap-2" data-testid="mcp-project">
            <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1">
              <h3 className="font-mono text-xs break-all text-muted-foreground">{project.root}</h3>
            </Sticky>
            {project.problem && <Notice tone="warning">{PROJECT_PROBLEMS[project.problem]}</Notice>}
            <ul className="flex flex-col gap-2">
              {project.servers.map((server) => <ProjectServerCard key={server.name} server={server} />)}
            </ul>
          </section>
        ))}
        {omitted > 0 && <p className="text-xs text-muted-foreground">{projectsOmitted(omitted)}</p>}
      </StickyStack>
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
      <ResourceHeader description={MCP_DETAIL}>
        <RefreshButton refresh={mcp.refresh} busy={mcp.busy || view.state === "loading"} testId="mcp-refresh" />
      </ResourceHeader>
      <McpNotices mcp={mcp} signIn={signIn} />
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_MCP}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="mcp-unsupported">{MCP_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="mcp-unreadable">{view.message}</Notice>}
      {view.state === "ready" && (
        <>
          <OwnServers servers={view.reply.servers} mcp={mcp} signIn={signIn} />
          {view.reply.lent && <LentServers lent={view.reply.lent} />}
          <p className="text-sm text-muted-foreground">
            <Link to="/hub/mcp" className="text-primary underline-offset-2 hover:underline" data-testid="mcp-manage-on-hub">{node === SELF_NODE ? LEND_ON_HUB : MANAGE_ON_HUB}</Link>
          </p>
          {view.reply.projects.length > 0 && <ProjectServers projects={view.reply.projects} omitted={view.reply.projects_omitted} />}
        </>
      )}
      <McpSignInDialog signIn={signIn} />
    </section>
  )
}
