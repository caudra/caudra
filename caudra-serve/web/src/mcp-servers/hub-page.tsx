import { useState } from "react"
import { GlobeIcon, RefreshCwIcon, ServerCogIcon, TerminalIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, useNodeLabel } from "#web/hub-accounts/accounts-page"
import { AddServer, asksSignIn, asksSignInOnMachine, LOADING_MCP, McpNotices, ServerCard, ServerList, useServerEditor, type CardActions } from "#web/mcp-servers/server-list"
import { McpSignInDialog } from "#web/mcp-servers/sign-in-dialog"
import { useFleetMcp, useMcpSignIn, useNodeMcp, type McpSignIn, type NodeMcp } from "@/headless/use-mcp-servers"
import { NEVER_LENT } from "@/hub-accounts/text"
import { SELF_NODE } from "@/lib/node"
import type { FleetMcpServer } from "@/mcp-servers/api"
import {
  assignedTo,
  AUTH_LABELS,
  HUB_MCP_DETAIL,
  HUB_REMOVE_DETAIL,
  HUB_SIGN_IN,
  MCP_SERVERS,
  NO_HUB_MCP,
  REFUSED_DETAIL,
  sendsHeaders,
  SHARED_IDENTITY,
  SIGN_IN,
  SIGN_IN_AGAIN,
  signInOnMachine,
  SIGNED_OUT_DETAIL,
  TURN_OFF,
  TURN_OFF_WAITS,
  turnOffLent,
  turnOffTitle,
  unlendableText,
  unresolvedHeaders,
} from "@/mcp-servers/text"

const REFRESH = "Refresh"
const SIGN_IN_DETAILS = { signed_out: SIGNED_OUT_DETAIL, refused: REFUSED_DETAIL } as const

const sameNodes = (first: readonly string[], second: readonly string[]) => first.length === second.length && first.every((node) => second.includes(node))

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

/** Which nodes a server is assigned to, why the hub keeps it to itself, where its sign-in stands, and Manage nodes. */
function Lending({ server, label, signIn, offersSignIn, onChanged }: { server: FleetMcpServer; label: (node: string) => string; signIn: McpSignIn; offersSignIn: boolean; onChanged: () => void }) {
  const [managed, setManaged] = useState(false)
  const signing = server.sign_in === "signed_out" || server.sign_in === "refused" ? server.sign_in : null
  return (
    <>
      {(server.lendable || server.nodes.length > 0) && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-assigned">{assignedTo(server.nodes.map(label))}</p>}
      {!server.lendable && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-unlendable">{unlendableText(server.unlendable, server.reason)}</p>}
      {server.unresolved.length > 0 && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-unresolved">{unresolvedHeaders(server.unresolved)}</p>}
      {signing && <p className="mt-1 text-xs text-muted-foreground">{SIGN_IN_DETAILS[signing]}</p>}
      {signing && offersSignIn && server.url_reference && <p className="mt-1 text-xs text-muted-foreground" data-testid="hub-mcp-sign-in-on-machine">{signInOnMachine(server.name)}</p>}
      {server.shared_identity && <div className="mt-1.5"><Notice tone="warning" data-testid="hub-mcp-shared">{SHARED_IDENTITY}</Notice></div>}
      <div className="mt-2 flex flex-wrap gap-2 empty:hidden">
        {signing && offersSignIn && !server.url_reference && (
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={signIn.busy} onClick={() => void signIn.start(server.name)} data-testid="hub-mcp-sign-in">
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
    </>
  )
}

/** A server the lending list names but the hub's own list does not hold, such as one read before a change landed. */
function LentOnlyCard({ server, label, signIn, onChanged }: { server: FleetMcpServer; label: (node: string) => string; signIn: McpSignIn; onChanged: () => void }) {
  const meta = (
    <>
      {server.url && <span className="font-mono break-all">{server.url}</span>}
      {server.headers.length > 0 && <span>· {sendsHeaders(server.headers)}</span>}
    </>
  )
  return (
    <ListCard icon={server.transport === "stdio" ? TerminalIcon : GlobeIcon} title={server.name} pills={<LendingPills server={server} owned={false} />} meta={meta} data-testid="hub-mcp-server" data-server={server.name}>
      <Lending server={server} label={label} signIn={signIn} offersSignIn onChanged={onChanged} />
    </ListCard>
  )
}

interface HubCardProps extends CardActions {
  lent: FleetMcpServer | undefined
  mcp: NodeMcp
  signIn: McpSignIn
  label: (node: string) => string
  turn: (enabled: boolean) => void
  turnOffWaits: string | undefined
  onChanged: () => void
}

function HubServerCard({ server, lent, mcp, signIn, label, turnOffWaits, onChanged, ...actions }: HubCardProps) {
  return (
    <ServerCard
      {...actions}
      server={server}
      mcp={mcp}
      signIn={signIn}
      pills={lent && <LendingPills server={lent} owned />}
      showSignedIn={lent?.sign_in === undefined ? undefined : lent.sign_in === "signed_in"}
      shownUrl={lent?.url}
      turnOffWaits={turnOffWaits}
      testId="hub-mcp-server"
    >
      {lent && <Lending server={lent} label={label} signIn={signIn} offersSignIn={!asksSignIn(server, mcp) && !asksSignInOnMachine(server, mcp)} onChanged={onChanged} />}
    </ServerCard>
  )
}

/** The hub's own MCP servers in one place: each one's card from its global mcp.toml, changed, turned on or off and
 * signed in to here, with what the hub lends of it and to which nodes, changed with Manage nodes. */
export function HubMcpPage() {
  const fleet = useFleetMcp()
  const mcp = useNodeMcp(SELF_NODE, fleet.reload)
  const signIn = useMcpSignIn(SELF_NODE, mcp.signedIn)
  const label = useNodeLabel()
  const { view } = mcp
  const own = view.state === "ready" ? view.reply.servers : []
  const editor = useServerEditor(own)
  const [turningOff, setTurningOff] = useState<FleetMcpServer | null>(null)
  const lending = new Map((fleet.servers ?? []).map((server) => [server.name, server]))
  const lentOnly = (fleet.servers ?? []).filter((server) => !editor.taken.includes(server.name))
  const turn = (name: string) => (enabled: boolean) => {
    if (enabled) return void mcp.toggle(name, enabled)
    if (!fleet.current) return
    const lent = lending.get(name)
    if (lent !== undefined && lent.nodes.length > 0) setTurningOff(lent)
    else void mcp.toggle(name, enabled)
  }
  /** Turns the server off when the nodes it is lent to are still the ones the confirmation named, or none, and asks
   * again naming them when they changed. */
  const confirmTurnOff = () => {
    if (turningOff === null || !fleet.current) return
    const now = lending.get(turningOff.name)
    if (now === undefined || now.nodes.length === 0 || sameNodes(now.nodes, turningOff.nodes)) void mcp.toggle(turningOff.name, false)
    else setTurningOff(now)
  }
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
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={refresh} title={REFRESH} data-testid="hub-mcp-refresh">
              <RefreshCwIcon />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
            <AddServer editor={editor} mcp={mcp} />
          </>
        }
      />
      <McpNotices mcp={mcp} signIn={signIn} />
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
            card={(actions) => <HubServerCard {...actions} lent={lending.get(actions.server.name)} mcp={mcp} signIn={signIn} label={label} turn={turn(actions.server.name)} turnOffWaits={fleet.current ? undefined : TURN_OFF_WAITS} onChanged={fleet.reload} />}
            empty={lentOnly.length === 0 && <EmptyState icon={ServerCogIcon} action={<AddServer editor={editor} mcp={mcp} testId="mcp-add-empty" />} data-testid="hub-mcp-empty">{NO_HUB_MCP}</EmptyState>}
          />
          {lentOnly.length > 0 && (
            <ul className="flex flex-col gap-2">
              {lentOnly.map((server) => <LentOnlyCard key={server.name} server={server} label={label} signIn={signIn} onChanged={fleet.reload} />)}
            </ul>
          )}
        </div>
      )}
      <ConfirmAction
        open={turningOff !== null}
        onOpenChange={(open) => { if (!open) setTurningOff((shown) => (shown === turningOff ? null : shown)) }}
        title={turnOffTitle(turningOff?.name ?? "")}
        detail={turnOffLent((turningOff?.nodes ?? []).map(label))}
        confirm={TURN_OFF}
        destructive={false}
        onConfirm={confirmTurnOff}
        testId="hub-mcp-turn-off-confirm"
      />
      <McpSignInDialog signIn={signIn} />
    </>
  )
}
