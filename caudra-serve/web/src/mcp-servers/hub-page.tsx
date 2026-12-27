import { useState } from "react"
import { GlobeIcon, LogInIcon, ServerCogIcon, TerminalIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, ResourceActions, useNodeLabel } from "#web/hub-provider-accounts/providers-page"
import type { HubRow } from "#web/hub-provider-accounts/manage-nodes"
import { AddServer, asksSignIn, asksSignInOnMachine, LOADING_MCP, McpNotices, ServerCard, ServerList, useServerEditor, type CardActions } from "#web/mcp-servers/server-list"
import { McpSignInDialog } from "#web/mcp-servers/sign-in-dialog"
import { AccessFailure, ItemAccess, useItemAccess, type AccessList } from "#web/spaces/item-access"
import { useFleetMcp, useMcpSignIn, useNodeMcp, type McpSignIn, type NodeMcp } from "@/headless/use-mcp-servers"
import { NEVER_LENT, usedBy } from "@/hub-provider-accounts/text"
import { SELF_NODE } from "@/lib/node"
import type { FleetMcpServer, McpServer } from "@/mcp-servers/api"
import {
  AUTH_LABELS,
  HUB_MCP_DETAIL,
  HUB_MCP_WORDS,
  HUB_REMOVE_DETAIL,
  HUB_SIGN_IN,
  MCP_SERVERS,
  NO_HUB_MCP,
  NODES_ONLY,
  ON_THIS_HUB,
  onThisHubLabel,
  REFUSED_DETAIL,
  sendsHeaders,
  SHARED_IDENTITY,
  SIGN_IN,
  SIGN_IN_AGAIN,
  signInOnMachine,
  SIGNED_OUT_DETAIL,
  unlendableText,
  unresolvedHeaders,
} from "@/mcp-servers/text"

const SIGN_IN_DETAILS = { signed_out: SIGNED_OUT_DETAIL, refused: REFUSED_DETAIL } as const

/** How the hub lends a server, as pills: how a node signs in, that it is never lent, and the hub's own sign-in,
 * which a card that shows the server's own Signed in leaves out. */
function LendingPills({ server, owned }: { server: FleetMcpServer; owned: boolean }) {
  return (
    <>
      {server.lendable && server.auth && <StatusPill size="sm" label={AUTH_LABELS[server.auth]} />}
      {!server.lendable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
      {server.sign_in && (server.sign_in !== "signed_in" || !owned) && (
        <StatusPill size="sm" tone={HUB_SIGN_IN[server.sign_in].tone} label={HUB_SIGN_IN[server.sign_in].label} data-testid="hub-mcp-sign-in-state" />
      )}
    </>
  )
}

/** Which nodes a server is assigned to, and this hub when `hub` uses it, why the hub keeps it to itself, where its
 * sign-in stands, and Manage nodes, which lists this hub first for a server of its own. */
function useLending({ server, label, signIn, offersSignIn, hub, onChanged }: { server: FleetMcpServer | undefined; label: (node: string) => string; signIn: McpSignIn; offersSignIn: boolean; hub?: HubRow; onChanged: () => void }) {
  const [managed, setManaged] = useState(false)
  if (!server) return {}
  const signing = server.sign_in === "signed_out" || server.sign_in === "refused" ? server.sign_in : null
  const details = (
    <>
      {(server.lendable || hub?.on || server.nodes.length > 0) && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-assigned">{usedBy(hub?.on ?? null, server.nodes.map(label))}</p>}
      {!server.lendable && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-unlendable">{unlendableText(server.unlendable, server.reason)}</p>}
      {server.unresolved.length > 0 && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-unresolved">{unresolvedHeaders(server.unresolved)}</p>}
      {signing && <p className="mt-1 text-xs text-muted-foreground">{SIGN_IN_DETAILS[signing]}</p>}
      {signing && offersSignIn && server.url_reference && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-sign-in-on-machine">{signInOnMachine(server.name)}</p>}
      {server.shared_identity && <div className="mt-1.5"><Notice tone="warning" data-testid="hub-mcp-shared">{SHARED_IDENTITY}</Notice></div>}
    </>
  )
  const actions = (
    <>
      {signing && offersSignIn && !server.url_reference && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={signIn.busy} onClick={() => void signIn.start(server.name)} data-testid="hub-mcp-sign-in">
          <LogInIcon />{signing === "refused" ? SIGN_IN_AGAIN : SIGN_IN}
        </Button>
      )}
      {(server.lendable || server.nodes.length > 0 || managed || hub?.changeable) && (
        <ManageNodes
          resource={{ kind: "mcp", name: server.name, keyless: server.auth === "none" }}
          name={server.name}
          lendable={server.lendable}
          unlendable={server.lendable ? undefined : unlendableText(server.unlendable, server.reason)}
          sharingWarning={server.auth === "none" ? undefined : SHARED_IDENTITY}
          hub={hub}
          onChanged={onChanged}
          onOpened={() => setManaged(true)}
        />
      )}
    </>
  )
  return { details, actions }
}

/** A server the lending list names but the hub's own list does not hold, such as one read before a change landed. */
function LentOnlyCard({ server, label, signIn, access, onChanged }: { server: FleetMcpServer; label: (node: string) => string; signIn: McpSignIn; access: AccessList; onChanged: () => void }) {
  const { details, actions } = useLending({ server, label, signIn, offersSignIn: true, onChanged })
  const header = <><LendingPills server={server} owned={false} /><ResourceActions>{actions}</ResourceActions></>
  const meta = (
    <>
      {server.url && <span className="font-mono break-all">{server.url}</span>}
      {server.headers.length > 0 && <span>· {sendsHeaders(server.headers)}</span>}
    </>
  )
  return (
    <ListCard icon={server.transport === "stdio" ? TerminalIcon : GlobeIcon} title={server.name} pills={header} meta={meta} data-testid="hub-mcp-server" data-server={server.name}>
      {details}
      <ItemAccess access={access} item={server.name} />
    </ListCard>
  )
}

interface HubCardProps extends CardActions {
  access: AccessList
  lent: FleetMcpServer | undefined
  mcp: NodeMcp
  signIn: McpSignIn
  label: (node: string) => string
  onChanged: () => void
}

/** This hub's row of Manage nodes for its own `server`: whether its own sessions use it, set as its switch sets it. */
const hubRow = (server: McpServer, mcp: NodeMcp): HubRow => ({
  on: server.enabled,
  changeable: mcp.canWrite,
  set: (on) => mcp.setEnabled(server.name, on),
  reread: mcp.refresh,
  ...HUB_MCP_WORDS,
})

function HubServerCard({ server, lent, mcp, signIn, label, access, onChanged, ...actions }: HubCardProps) {
  const offersSignIn = !asksSignIn(server, mcp) && !asksSignInOnMachine(server, mcp)
  const lending = useLending({ server: lent, label, signIn, offersSignIn, hub: hubRow(server, mcp), onChanged })
  return (
    <ServerCard
      {...actions}
      server={server}
      mcp={mcp}
      signIn={signIn}
      pills={lent && <LendingPills server={lent} owned />}
      headerActions={(toggle, login, menu) => <ResourceActions>{toggle}{login}{lending.actions}{menu}</ResourceActions>}
      showSignedIn={lent?.sign_in === undefined ? undefined : lent.sign_in === "signed_in"}
      shownUrl={lent?.url}
      switchText={{ shown: ON_THIS_HUB, label: onThisHubLabel(server.name) }}
      offLabel={lent !== undefined && lent.nodes.length > 0 ? NODES_ONLY : undefined}
      testId="hub-mcp-server"
    >
      {lending.details}
      <ItemAccess access={access} item={server.name} />
    </ServerCard>
  )
}

/** The hub's own MCP servers in one place: each one's card from its global mcp.toml, changed, turned on or off for this
 * hub's own sessions and signed in to here, with what the hub lends of it and to which nodes, changed with Manage
 * nodes. Turning a server off for this hub leaves the nodes it is lent to holding it. */
export function HubMcpPage() {
  const fleet = useFleetMcp()
  const mcp = useNodeMcp(SELF_NODE, fleet.reload)
  const signIn = useMcpSignIn(SELF_NODE, mcp.signedIn)
  const label = useNodeLabel()
  const { view } = mcp
  const own = view.state === "ready" ? view.reply.servers : []
  const editor = useServerEditor(own)
  const lending = new Map((fleet.servers ?? []).map((server) => [server.name, server]))
  const lentOnly = (fleet.servers ?? []).filter((server) => !editor.taken.includes(server.name))
  const access = useItemAccess("mcp_server", view.state === "ready" ? [...editor.taken, ...lentOnly.map(({ name }) => name)] : [])
  const refresh = () => {
    fleet.reload()
    void mcp.refresh()
  }
  return (
    <>
      <PageHeader
        title={MCP_SERVERS}
        topic="hub-mcp"
        description={HUB_MCP_DETAIL}
        actions={
          <>
            <RefreshButton refresh={refresh} busy={mcp.busy || view.state === "loading"} testId="hub-mcp-refresh" />
            <AddServer editor={editor} mcp={mcp} />
          </>
        }
      />
      <McpNotices mcp={mcp} signIn={signIn} />
      <AccessFailure lists={[access]} />
      {fleet.failure && <Notice tone="danger" role="alert" data-testid="hub-mcp-failed">{fleet.failure}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="mcp-unreadable">{view.message}</Notice>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_MCP}</p>}
      {view.state === "ready" && (
        <div className="flex flex-col gap-2" data-testid="hub-mcp">
          <ServerList
            servers={own}
            mcp={mcp}
            editor={editor}
            removeDetail={HUB_REMOVE_DETAIL}
            card={(actions) => <HubServerCard {...actions} lent={lending.get(actions.server.name)} mcp={mcp} signIn={signIn} access={access} label={label} onChanged={fleet.reload} />}
            empty={lentOnly.length === 0 && <EmptyState icon={ServerCogIcon} action={<AddServer editor={editor} mcp={mcp} testId="mcp-add-empty" />} data-testid="hub-mcp-empty">{NO_HUB_MCP}</EmptyState>}
          />
          {lentOnly.length > 0 && (
            <ul className="flex flex-col gap-2">
              {lentOnly.map((server) => <LentOnlyCard key={server.name} server={server} label={label} signIn={signIn} access={access} onChanged={fleet.reload} />)}
            </ul>
          )}
        </div>
      )}
      <McpSignInDialog signIn={signIn} />
    </>
  )
}
