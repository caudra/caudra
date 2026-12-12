import { lazy, Suspense, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react"
import { Link, Outlet, useNavigate, useParams } from "@tanstack/react-router"
import { MessagesSquareIcon, NetworkIcon, RefreshCwIcon, SearchIcon } from "lucide-react"
import { cn } from "cn"

import { MachineCredentials } from "#web/credentials/panel"
import { BulkApply } from "#web/bulk/bulk-apply"
import { BulkReceipt } from "#web/bulk/receipt"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import type { HelpTopic } from "#web/docs/help-button"
import { PageHeader } from "#web/fleet/layout"
import { MESSAGING_PATH } from "#web/messaging/search"
import { NodeHubCredentials } from "#web/hub-credentials/node-assignment"
import type { Credentials } from "@/credentials/api"
import { APPLY_SETTING, APPLY_STRATEGY } from "@/bulk/words"
import { useFleetCredentials } from "@/headless/use-credentials"
import { useNodeOperations } from "@/headless/use-node-library"
import { LIBRARY_READ_OPERATION } from "@/library/api"
import { MEMORY_READ_OPERATION } from "@/memory/api"
import { READ_PROVIDERS } from "@/providers/api"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import { CREDENTIALS_NOT_READ, LOADING_CREDENTIALS, LOADING_SETTINGS, matchingNodes, NODE_SECTION_LABELS, NODE_SECTIONS, REVOKED_CREDENTIALS, selectAll, type NodeSection } from "@/nodes/fleet"
import { HubOverview, NodeList, NodeOverview, NODES_DETAIL, NodesProblem } from "#web/nodes/nodes-panel"
import { PairDialog } from "#web/nodes/pair-dialog"
import { useNodeParam, useNodeSection, useSettingsSection } from "#web/router"
import { hubName, listedNodes, useApp } from "@/store"

export const NO_SUCH_NODE = "No node with this id is paired with this server."
export const NODE_PICKER = "Node"
export const CREDENTIALS_NOT_READ_AGAIN = "Caudra could not read the credentials again. The page shows them as last read and keeps your unsaved changes."
export const SEARCH_MACHINES = "Search nodes"
export const CLEAR_SELECTION = "Clear"
export const selectedCount = (count: number) => `${count} selected`
export const MESSAGING_ON_NODE = "Show in Messaging"
const SECTION_LINK =
  "flex min-h-9 items-center border-b-2 border-transparent px-3 text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:border-primary aria-[current=page]:font-medium aria-[current=page]:text-foreground"
const ModelsPage = lazy(() => import("#web/models/models-page").then((module) => ({ default: module.ModelsPage })))
const McpServersPage = lazy(() => import("#web/mcp-servers/servers-page").then((module) => ({ default: module.McpServersPage })))
const EnvPage = lazy(() => import("#web/env/node-env-page").then((module) => ({ default: module.NodeEnvPage })))
const SettingsPage = lazy(() => import("#web/settings/settings-page").then((module) => ({ default: module.SettingsPage })))
const CredentialPools = lazy(() => import("#web/credentials/pools").then((module) => ({ default: module.CredentialPools })))
const LibraryPage = lazy(() => import("#web/library/node-library-page").then((module) => ({ default: module.NodeLibraryPage })))
const MemoryPage = lazy(() => import("#web/memory/collections-page").then((module) => ({ default: module.NodeMemoryPage })))
const MemoryCollection = lazy(() => import("#web/memory/collection-page").then((module) => ({ default: module.CollectionView })))
const MemoryNote = lazy(() => import("#web/memory/note-page").then((module) => ({ default: module.NoteView })))
const ProvidersPage = lazy(() => import("#web/providers/providers-page").then((module) => ({ default: module.ProvidersPage })))
const SECTION_HELP: Record<NodeSection, HelpTopic> = { overview: "node", usage: "node-usage", credentials: "node-credentials", models: "node-models", providers: "node-providers", mcp: "node-mcp", env: "node-env", library: "node-library", memory: "node-memory", settings: "node-settings" }

/** The operation a node lists for each section that only some nodes answer. */
const SECTION_OPERATIONS: Partial<Record<NodeSection, string>> = { library: LIBRARY_READ_OPERATION, memory: MEMORY_READ_OPERATION, providers: READ_PROVIDERS }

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

/** Every machine with its state and quotas; each opens its own pages. Once another machine is paired, a search
 * narrows the list and boxes choose machines to apply a setting or a credential strategy to at once. */
export function NodesPage() {
  const navigate = useNavigate()
  const { nodes } = useFleetCredentials()
  useListedNodes()
  const hub = useApp(hubName)
  const paired = useApp(listedNodes).filter((node) => node.kind === "remote" && node.revoked_at === null)
  const [chosen, setChosen] = useState<ReadonlySet<NodeId>>(new Set())
  const [query, setQuery] = useState("")
  const [applying, setApplying] = useState<"setting" | "strategy" | null>(null)
  const [open, setOpen] = useState(false)
  const opener = useRef<HTMLButtonElement | null>(null)
  const id = useId()
  const choose = (node: NodeId, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(node)
    else next.delete(node)
    setChosen(next)
  }
  const matching = matchingNodes([{ id: SELF_NODE, label: hub }, ...paired], query).map((node) => node.id)
  const chosenMatching = matching.filter((node) => chosen.has(node)).length
  const chooseMatching = () => {
    const on = chosenMatching < matching.length
    const next = new Set(chosen)
    for (const node of matching) {
      if (on) next.add(node)
      else next.delete(node)
    }
    setChosen(next)
  }
  const start = (kind: "setting" | "strategy", button: HTMLButtonElement) => {
    opener.current = button
    setApplying(kind)
    setOpen(true)
  }
  const selecting = paired.length > 0
  return (
    <>
      <PageHeader title="Nodes" topic="nodes" description={NODES_DETAIL} actions={<PairDialog />} />
      <BulkReceipt />
      {selecting && (
        <Sticky className="-mx-4 -my-2 flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-2" data-testid="nodes-search-bar">
          <div className="relative min-w-48 flex-1">
            <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input type="search" aria-label={SEARCH_MACHINES} placeholder={SEARCH_MACHINES} value={query} onChange={(event) => setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="nodes-search" />
          </div>
          {matching.length > 0 && (
            <div className="flex items-center gap-2">
              <Checkbox id={`${id}-all`} checked={chosenMatching === 0 ? false : chosenMatching === matching.length ? true : "indeterminate"} onCheckedChange={chooseMatching} className="pointer-coarse:size-5" data-testid="nodes-select-all" />
              <Label htmlFor={`${id}-all`}>{selectAll(matching.length, query.trim() !== "")}</Label>
            </div>
          )}
        </Sticky>
      )}
      <NodeList credentials={nodes} onOpen={(node) => void navigate({ to: "/nodes/$node/overview", params: { node } })} selection={selecting ? { chosen, choose, query } : undefined} />
      {chosen.size > 0 && (
        <div role="region" aria-label={selectedCount(chosen.size)} className="sticky bottom-0 z-10 -mx-1 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="nodes-selection-bar">
          <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
            <span role="status" className="text-sm font-medium">{selectedCount(chosen.size)}</span>
            <Button size="sm" variant="ghost" onClick={() => setChosen(new Set())} className="pointer-coarse:min-h-11" data-testid="nodes-clear-selection">{CLEAR_SELECTION}</Button>
            <div className="ml-auto flex flex-wrap gap-2">
              <Button size="sm" variant="outline" onClick={(event) => start("setting", event.currentTarget)} className="pointer-coarse:min-h-11" data-testid="nodes-apply-setting">{APPLY_SETTING}</Button>
              <Button size="sm" variant="outline" onClick={(event) => start("strategy", event.currentTarget)} className="pointer-coarse:min-h-11" data-testid="nodes-apply-strategy">{APPLY_STRATEGY}</Button>
            </div>
          </div>
        </div>
      )}
      {applying && <BulkApply key={applying} start={applying} preset={[...chosen]} open={open} onOpenChange={setOpen} opener={opener} />}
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
  const operations = useNodeOperations(id)
  const shownSections = NODE_SECTIONS.filter((shown) => {
    const needed = SECTION_OPERATIONS[shown]
    return shown === section || needed === undefined || operations.includes(needed)
  })
  const known = id === SELF_NODE || node !== undefined
  if (id === null || (listed && !known)) {
    return <EmptyState icon={NetworkIcon} data-testid="no-such-node">{NO_SUCH_NODE}</EmptyState>
  }
  if (!known) return <NodesProblem />
  return (
    <StickyStack
      tuck
      className="-mx-4 -mt-2 flex flex-col gap-2 px-4 pt-2 data-stuck:border-transparent"
      data-testid="node-header"
      header={
        <>
          <PageHeader title={id === SELF_NODE || node === undefined ? hub : node.label} topic={SECTION_HELP[section]} actions={<NodePicker current={id} section={section} />} />
          <nav aria-label="Node pages" className="flex gap-1 overflow-x-auto border-b">
            {shownSections.map((shown) => (
              <Link key={shown} to={sectionPath(shown)} params={{ node: id }} className={SECTION_LINK} data-testid={`node-section-${shown}`}>
                {NODE_SECTION_LABELS[shown]}
              </Link>
            ))}
          </nav>
        </>
      }
    >
      <NodesProblem />
      {children}
    </StickyStack>
  )
}

/** The Messaging page's participants on node `node`. */
function MessagingLink({ node }: { node: NodeId }) {
  return (
    <Button asChild variant="outline" size="sm" className="self-start pointer-coarse:min-h-11">
      <Link to={MESSAGING_PATH} search={{ view: "participants", node }} data-testid="node-messaging">
        <MessagesSquareIcon />
        {MESSAGING_ON_NODE}
      </Link>
    </Button>
  )
}

export function NodeOverviewPage() {
  const { id, node } = useRoutedNode()
  const navigate = useNavigate()
  if (id === SELF_NODE) return <><HubOverview /><MessagingLink node={id} /></>
  return node ? <><NodeOverview key={node.id} node={node} onRemoved={() => void navigate({ to: "/nodes" })} /><MessagingLink node={node.id} /></> : null
}

export function NodeCredentialsPage() {
  const { id } = useRoutedNode()
  return id === null ? null : <NodeCredentials key={id} node={id} />
}

/** One machine's credentials, read again with new readings each time the page opens, and polled while it shows them. A
 * read that fails keeps the credentials last read on the page, and with them every unsaved change. */
function NodeCredentials({ node }: { node: NodeId }) {
  const { nodes, busy, refresh, reload } = useFleetCredentials(true, node, true)
  const revoked = useApp((state) => listedNodes(state).some((listed) => listed.id === node && listed.revoked_at !== null))
  const row = nodes?.find((shown) => shown.node === node)
  const status = nodes === null ? LOADING_CREDENTIALS : revoked ? REVOKED_CREDENTIALS : CREDENTIALS_NOT_READ
  const read = row?.problem === null && row.credentials?.revision !== undefined && row.credentials.providers.length > 0 ? row.credentials : null
  const [held, setHeld] = useState<Credentials | null>(null)
  if (read !== null && read !== held) setHeld(read)
  const unread = row !== undefined && row.problem !== null
  const changeable = revoked ? null : (read ?? (unread ? held : null))
  return (
    <section aria-label="Credentials" className="flex flex-col gap-3" data-testid="node-credentials">
      <div className="flex items-center">
        <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" disabled={busy} onClick={refresh}>
          <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
          Refresh
        </Button>
      </div>
      {row && changeable ? (
        <>
          {unread && <Notice tone="warning" data-testid="credentials-not-read-again">{CREDENTIALS_NOT_READ_AGAIN}</Notice>}
          <Suspense fallback={<MachineCredentials row={row} named={false} />}>
            <CredentialPools node={node} credentials={changeable} reload={reload} />
          </Suspense>
        </>
      ) : row ? (
        <MachineCredentials row={row} named={false} />
      ) : (
        <p role="status" className="text-muted-foreground" data-testid="node-credentials-status">{status}</p>
      )}
      {node !== SELF_NODE && !revoked && <NodeHubCredentials node={node} />}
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
  if (id === null) return null
  return (
    <Suspense fallback={<p role="status" className="text-muted-foreground" data-testid="settings-status">{LOADING_SETTINGS}</p>}>
      <SettingsPage key={id} node={id} section={section} instances={instances} />
    </Suspense>
  )
}

export function NodeModelsPage() {
  const { id } = useRoutedNode()
  return id === null ? null : <Suspense fallback={null}><ModelsPage key={id} node={id} /></Suspense>
}

export function NodeProvidersPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <ProvidersPage key={id} node={id} />
    </Suspense>
  )
}

export function NodeEnvPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <EnvPage key={id} node={id} />
    </Suspense>
  )
}

export function NodeLibraryPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <LibraryPage key={id} node={id} />
    </Suspense>
  )
}

export function NodeMcpPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <McpServersPage key={id} node={id} />
    </Suspense>
  )
}

export function NodeMemoryPage() {
  const { id } = useRoutedNode()
  if (id === null) return null
  return (
    <Suspense fallback={null}>
      <MemoryPage key={id} node={id} />
    </Suspense>
  )
}

export function NodeMemoryCollectionPage() {
  const { id } = useRoutedNode()
  const { collection } = useParams({ strict: false })
  if (id === null || collection === undefined) return null
  return (
    <Suspense fallback={null}>
      <MemoryCollection key={`${id}/${collection}`} owner={id} id={collection} />
    </Suspense>
  )
}

export function NodeMemoryNotePage() {
  const { id } = useRoutedNode()
  const { collection, name } = useParams({ strict: false })
  if (id === null || collection === undefined || name === undefined) return null
  return (
    <Suspense fallback={null}>
      <MemoryNote key={`${id}/${collection}/${name}`} owner={id} collection={collection} name={name} />
    </Suspense>
  )
}
