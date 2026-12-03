import { lazy, Suspense, useEffect, useMemo, useState, type ReactNode } from "react"
import { Link, Outlet, useNavigate } from "@tanstack/react-router"
import { NetworkIcon, RefreshCwIcon } from "lucide-react"
import { cn } from "cn"

import { MachineAccounts } from "#web/accounts/panel"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import type { HelpTopic } from "#web/docs/help-button"
import { PageHeader } from "#web/fleet/layout"
import { NodeHubAccounts } from "#web/hub-accounts/node-assignment"
import type { Accounts } from "@/accounts/api"
import { useFleetAccounts } from "@/headless/use-accounts"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import { ACCOUNTS_NOT_READ, LOADING_ACCOUNTS, NODE_SECTION_LABELS, NODE_SECTIONS, REVOKED_ACCOUNTS, type NodeSection } from "@/nodes/fleet"
import { HubOverview, NodeList, NodeOverview, NODES_DETAIL, NodesProblem } from "#web/nodes/nodes-panel"
import { PairDialog } from "#web/nodes/pair-dialog"
import { useNodeParam, useNodeSection, useSettingsSection } from "#web/router"
import { SettingsPage } from "#web/settings/settings-page"
import { hubName, listedNodes, useApp } from "@/store"

export const NO_SUCH_NODE = "No node with this id is paired with this server."
export const NODE_PICKER = "Node"
export const ACCOUNTS_NOT_READ_AGAIN = "Caudra could not read the accounts again. The page shows them as last read and keeps your unsaved changes."
const SECTION_LINK =
  "flex min-h-9 items-center border-b-2 border-transparent px-3 text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:border-primary aria-[current=page]:font-medium aria-[current=page]:text-foreground"
const ModelsPage = lazy(() => import("#web/models/models-page").then((module) => ({ default: module.ModelsPage })))
const AccountPools = lazy(() => import("#web/accounts/pools").then((module) => ({ default: module.AccountPools })))
const SECTION_HELP: Record<NodeSection, HelpTopic> = { overview: "node", accounts: "node-accounts", models: "node-models", settings: "node-settings" }

/** Where `section` of a node's pages lives. */
function sectionPath(section: NodeSection) {
  return `/nodes/$node/${section}` as const
}

/** The node the address names, null when it names none this server lists. */
function useRoutedNode() {
  const param = useNodeParam()
  const listed = useApp(listedNodes)
  const parsed = nodeIdSchema.safeParse(param)
  if (!parsed.success) return { id: null, node: undefined }
  return { id: parsed.data, node: listed.find((node) => node.id === parsed.data) }
}

/** Lists the nodes once, as the page opens; the event stream keeps them current after. */
function useListedNodes() {
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    void refresh()
  }, [refresh])
}

/** Every machine with its state and quotas; each opens its own pages. */
export function NodesPage() {
  const navigate = useNavigate()
  const { nodes } = useFleetAccounts()
  useListedNodes()
  return (
    <>
      <PageHeader title="Nodes" topic="nodes" description={NODES_DETAIL} actions={<PairDialog />} />
      <NodeList accounts={nodes} onOpen={(node) => void navigate({ to: "/nodes/$node/overview", params: { node } })} />
    </>
  )
}

/** Switches to another machine's page of the same section, and of the same settings section. */
function NodePicker({ current, section }: { current: NodeId; section: NodeSection }) {
  const navigate = useNavigate()
  const hub = useApp(hubName)
  const paired = useApp(listedNodes).filter((node) => node.kind === "remote")
  const settingsSection = useSettingsSection()
  const pick = (node: string) => {
    if (section === "settings" && settingsSection !== undefined) void navigate({ to: "/nodes/$node/settings/$section", params: { node, section: settingsSection } })
    else void navigate({ to: sectionPath(section), params: { node } })
  }
  return (
    <Select value={current} onValueChange={pick}>
      <SelectTrigger aria-label={NODE_PICKER} size="sm" className="min-w-40 pointer-coarse:min-h-11" data-testid="node-picker">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={SELF_NODE}>{hub}</SelectItem>
        {paired.map((node) => (
          <SelectItem key={node.id} value={node.id}>
            {node.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** A machine's pages: its name, a picker of the others, and a tab for each section over `children`, the section's route by default. */
export function NodePage({ children = <Outlet /> }: { children?: ReactNode }) {
  const { id, node } = useRoutedNode()
  const hub = useApp(hubName)
  const listed = useApp((state) => state.nodeListing?.kind === "listed")
  const section = useNodeSection()
  useListedNodes()
  const known = id === SELF_NODE || node !== undefined
  if (id === null || (listed && !known)) {
    return <EmptyState icon={NetworkIcon} data-testid="no-such-node">{NO_SUCH_NODE}</EmptyState>
  }
  if (!known) return <NodesProblem />
  return (
    <>
      <PageHeader title={id === SELF_NODE || node === undefined ? hub : node.label} topic={SECTION_HELP[section]} actions={<NodePicker current={id} section={section} />} />
      <nav aria-label="Node pages" className="flex gap-1 overflow-x-auto border-b">
        {NODE_SECTIONS.map((shown) => (
          <Link key={shown} to={sectionPath(shown)} params={{ node: id }} className={SECTION_LINK} data-testid={`node-section-${shown}`}>
            {NODE_SECTION_LABELS[shown]}
          </Link>
        ))}
      </nav>
      <NodesProblem />
      {children}
    </>
  )
}

export function NodeOverviewPage() {
  const { id, node } = useRoutedNode()
  if (id === SELF_NODE) return <HubOverview />
  return node ? <NodeOverview key={node.id} node={node} /> : null
}

export function NodeAccountsPage() {
  const { id } = useRoutedNode()
  return id === null ? null : <NodeAccounts key={id} node={id} />
}

/** One machine's accounts, read again with new readings each time the page opens, and polled while it shows them. A
 * read that fails keeps the accounts last read on the page, and with them every unsaved change. */
function NodeAccounts({ node }: { node: NodeId }) {
  const { nodes, busy, refresh, reload } = useFleetAccounts(true, node, true)
  const revoked = useApp((state) => listedNodes(state).some((listed) => listed.id === node && listed.revoked_at !== null))
  const row = nodes?.find((shown) => shown.node === node)
  const status = nodes === null ? LOADING_ACCOUNTS : revoked ? REVOKED_ACCOUNTS : ACCOUNTS_NOT_READ
  const read = row?.problem === null && row.accounts?.revision !== undefined && row.accounts.providers.length > 0 ? row.accounts : null
  const [held, setHeld] = useState<Accounts | null>(null)
  if (read !== null && read !== held) setHeld(read)
  const unread = row !== undefined && row.problem !== null
  const changeable = revoked ? null : (read ?? (unread ? held : null))
  return (
    <section aria-label="Accounts" className="flex flex-col gap-3" data-testid="node-accounts">
      <div className="flex items-center">
        <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" disabled={busy} onClick={refresh}>
          <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
          Refresh
        </Button>
      </div>
      {row && changeable ? (
        <>
          {unread && <Notice tone="warning" data-testid="accounts-not-read-again">{ACCOUNTS_NOT_READ_AGAIN}</Notice>}
          <Suspense fallback={<MachineAccounts row={row} named={false} />}>
            <AccountPools node={node} accounts={changeable} reload={reload} />
          </Suspense>
        </>
      ) : row ? (
        <MachineAccounts row={row} named={false} />
      ) : (
        <p role="status" className="text-muted-foreground" data-testid="node-accounts-status">{status}</p>
      )}
      {node !== SELF_NODE && !revoked && <NodeHubAccounts node={node} />}
    </section>
  )
}

export function NodeSettingsPage() {
  const { id, node } = useRoutedNode()
  const section = useSettingsSection()
  const listed = useApp(listedNodes)
  const instances = useMemo(
    () => (id === SELF_NODE ? listed.filter((local) => local.kind === "local").flatMap((local) => local.instances) : (node?.instances ?? [])),
    [id, listed, node],
  )
  return id === null ? null : <SettingsPage key={id} node={id} section={section} instances={instances} />
}

export function NodeModelsPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <ModelsPage key={id} node={id} />
    </Suspense>
  )
}
