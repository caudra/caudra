import { useState } from "react"
import { Link } from "@tanstack/react-router"
import { GlobeIcon, RefreshCwIcon, ServerCogIcon, TerminalIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, useNodeLabel } from "#web/hub-accounts/accounts-page"
import { McpSignInDialog } from "#web/mcp-servers/sign-in-dialog"
import { useFleetMcp, useMcpSignIn, type McpSignIn } from "@/headless/use-mcp-servers"
import { NEVER_LENT } from "@/hub-accounts/text"
import { SELF_NODE } from "@/lib/node"
import type { FleetMcpServer } from "@/mcp-servers/api"
import {
  assignedTo,
  AUTH_LABELS,
  HUB_MCP_DETAIL,
  HUB_SIGN_IN,
  LOADING_HUB_MCP,
  MCP_SERVERS,
  NO_HUB_MCP,
  OWN_MCP,
  REFUSED_DETAIL,
  sendsHeaders,
  SHARED_IDENTITY,
  SIGN_IN,
  SIGN_IN_AGAIN,
  SIGNED_OUT_DETAIL,
  unlendableText,
} from "@/mcp-servers/text"

const REFRESH = "Refresh"
const SIGN_IN_DETAILS = { signed_out: SIGNED_OUT_DETAIL, refused: REFUSED_DETAIL } as const

function HubServerCard({ server, label, signIn, onChanged }: { server: FleetMcpServer; label: (node: string) => string; signIn: McpSignIn; onChanged: () => void }) {
  const [managed, setManaged] = useState(false)
  const signing = server.sign_in === "signed_out" || server.sign_in === "refused" ? server.sign_in : null
  const pills = (
    <>
      {server.lendable && server.auth && <StatusPill size="sm" label={AUTH_LABELS[server.auth]} />}
      {!server.lendable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
      {server.sign_in && <StatusPill size="sm" tone={HUB_SIGN_IN[server.sign_in].tone} label={HUB_SIGN_IN[server.sign_in].label} data-testid="hub-mcp-sign-in-state" />}
    </>
  )
  const meta = (
    <>
      {server.url && <span className="font-mono break-all">{server.url}</span>}
      {server.headers.length > 0 && <span>· {sendsHeaders(server.headers)}</span>}
      {(server.lendable || server.nodes.length > 0) && <span data-testid="hub-mcp-assigned">{server.url && "· "}{assignedTo(server.nodes.map(label))}</span>}
    </>
  )
  const actions = (
    <div className="mt-2 flex flex-wrap gap-2 empty:hidden">
      {signing && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={signIn.beginning === server.name} onClick={() => void signIn.start(server.name)} data-testid="hub-mcp-sign-in">
          {signing === "refused" ? SIGN_IN_AGAIN : SIGN_IN}
        </Button>
      )}
      {(server.lendable || server.nodes.length > 0 || managed) && (
        <ManageNodes
          resource={{ kind: "mcp", name: server.name, keyless: server.auth === "none" }}
          name={server.name}
          lendable={server.lendable}
          sharingWarning={server.auth === "none" ? undefined : SHARED_IDENTITY}
          onChanged={onChanged}
          onOpened={() => setManaged(true)}
        />
      )}
    </div>
  )
  return (
    <ListCard icon={server.transport === "stdio" ? TerminalIcon : GlobeIcon} title={server.name} pills={pills} meta={meta} data-testid="hub-mcp-server" data-server={server.name}>
      {!server.lendable && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-unlendable">{unlendableText(server.unlendable, server.reason)}</p>}
      {signing && <p className="mt-1 text-xs text-muted-foreground">{SIGN_IN_DETAILS[signing]}</p>}
      {server.shared_identity && <div className="mt-1.5"><Notice tone="warning" data-testid="hub-mcp-shared">{SHARED_IDENTITY}</Notice></div>}
      {actions}
    </ListCard>
  )
}

/** The hub's own MCP servers: which it may lend and why not, where its sign-in to each stands, and which nodes each
 * is assigned to, changed with Manage nodes. */
export function HubMcpPage() {
  const { servers, failure, reload } = useFleetMcp()
  const label = useNodeLabel()
  const signIn = useMcpSignIn(SELF_NODE, reload)
  return (
    <>
      <PageHeader
        title={MCP_SERVERS}
        topic="hub-mcp"
        description={
          <>
            {`${HUB_MCP_DETAIL} `}
            <Link to="/nodes/$node/mcp" params={{ node: SELF_NODE }} className="text-primary underline-offset-2 hover:underline" data-testid="hub-mcp-own">{OWN_MCP}</Link>
            .
          </>
        }
        actions={
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={reload} title={REFRESH} data-testid="hub-mcp-refresh">
            <RefreshCwIcon />
            <span className="max-sm:sr-only">{REFRESH}</span>
          </Button>
        }
      />
      {failure && <Notice tone="danger" role="alert" data-testid="hub-mcp-failed">{failure}</Notice>}
      {signIn.failure && <Notice tone="danger" role="alert" data-testid="hub-mcp-sign-in-refused">{signIn.failure}</Notice>}
      {servers === null && !failure && <p role="status" className="text-muted-foreground">{LOADING_HUB_MCP}</p>}
      {servers?.length === 0 && <EmptyState icon={ServerCogIcon}>{NO_HUB_MCP}</EmptyState>}
      {servers && servers.length > 0 && (
        <ul className="flex flex-col gap-2" data-testid="hub-mcp">
          {servers.map((server) => <HubServerCard key={server.name} server={server} label={label} signIn={signIn} onChanged={reload} />)}
        </ul>
      )}
      <McpSignInDialog signIn={signIn} />
    </>
  )
}
