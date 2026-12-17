import { useId, useRef, useState, type FormEvent } from "react"
import { PaletteIcon } from "lucide-react"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { CircleAlertIcon, CloudOffIcon, CopyIcon, FingerprintIcon, InfoIcon, NetworkIcon, OctagonXIcon, PauseIcon, PencilIcon, RotateCcwIcon, Trash2Icon, UnlinkIcon } from "lucide-react"

import { NODE_INCOMPATIBLE, type NodeProviderAccounts } from "@/provider-accounts/fleet"
import { AttentionMark } from "#web/attention/context"
import { ConfirmAction, type ConfirmActionProps } from "#web/components/surfaces/confirm-action"
import { CopyValue } from "#web/components/surfaces/copy-value"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { Pager } from "#web/components/surfaces/pager"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { formatTime } from "@/devices/text"
import { copy } from "#web/lib/clipboard"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { pageOf, usePage } from "@/lib/pages"
import { NO_LINKING, NODE_SCOPES, PROCESS_KINDS, type LinkedNode, type NodeInstance, type NodePolicy, type NodeScope } from "@/nodes/api"
import { NodeLimits } from "#web/nodes/limits-panel"
import { MachineMark, MarkGlyph, MACHINE_COLORS, MACHINE_SHAPES, saveMark, useMachineMark, type MarkChoice } from "#web/nodes/machine-mark"
import { attention, management, MANAGEMENT_TEXT, matchingNodes, NEEDS_ATTENTION, NODE_PAGES, quotaSummary, selectNode } from "@/nodes/fleet"
import { routeDetail, routeLabel, TRANSPORTS, type Route } from "@/lib/route"
import { hubName, listedNodes, localProcesses, OFFLINE, ONLINE, PAUSED, sessionCount, useApp } from "@/store"

export const NODES_DETAIL = "This server and the Caudra processes linked to it, with each machine's quotas."
export const NO_NODES = "No other machine is paired. Pair one to work with its sessions here."
export const HUB = "Hub"
export const HUB_DETAIL = "The server this page talks to"
export const LOCAL_PROCESSES_DETAIL = "Caudra processes on this machine that share the server's state directory. They link without pairing."
export const USE_HOST_NAME = "Use host name"
export { OFFLINE, ONLINE, PAUSED }
export const REVOKED = "Revoked"
export const NEEDS_UPDATE = "Needs update"
export const NODE_ID = "Node ID"
export const COPY_NODE_ID = "Copy node ID"
export const HUB_ID = "Hub ID"
export const COPY_HUB_ID = "Copy hub ID"
export const REVOKE_DETAIL =
  "For a lost machine or a key that may be compromised. Its links and sockets close, and it can never link again, even with a new invitation. To pair it again later, remove it instead. Its sessions keep running where it runs."
export const REMOVE_DETAIL =
  "Its links and sockets close, and this server takes back the provider accounts, models and memory collections it shared with the node. A new invitation pairs it again as a new node, without them. Its sessions keep running where it runs."
export const GRANTS_DETAIL = "What this server may use on the node. The node's link limits can still narrow it."
export const SCOPE_TEXT: Record<NodeScope, { label: string; detail: string }> = {
  sessions: { label: "Sessions", detail: "Open, start and attach to its sessions" },
  workbench: { label: "Workbench", detail: "Its files, changes and search" },
  terminal: { label: "Terminals", detail: "Open and type into its terminals" },
  browser: { label: "Browser", detail: "View and drive its browser" },
  mail: { label: "Messaging", detail: "Its agents send and receive mail here" },
  "mail:wake": { label: "Agent wake", detail: "Start its persistent agents when mail waits for them" },
  memory: { label: "Memory", detail: "Sync the global memory collections shared with it" },
  "mail:control": { label: "Membership control", detail: "Change its sessions' topic subscriptions, consumer groups and broadcasts. Pairing never grants it" },
}

/** How the instance's Caudra differs from the hub's, or null when it runs the same. */
export function versionSkew(instance: Pick<NodeInstance, "app_version">, hubVersion: string | null): string | null {
  return hubVersion === null || instance.app_version === hubVersion ? null : `Server runs ${hubVersion}`
}

function count(total: number, noun: string, nouns = `${noun}s`): string {
  return `${total} ${total === 1 ? noun : nouns}`
}

function nodeActions(label: string): string {
  return `Actions for ${label}`
}

/** The machines chosen on the Nodes page for a change to many at once, and the search that narrows the list. */
export interface NodeSelection {
  chosen: ReadonlySet<NodeId>
  choose: (node: NodeId, on: boolean) => void
  query: string
}

/** The box that chooses one machine, null without a selection. */
function SelectBox({ node, label, selection }: { node: NodeId; label: string; selection?: NodeSelection }) {
  if (!selection) return null
  return (
    <Checkbox
      checked={selection.chosen.has(node)}
      onCheckedChange={(checked) => selection.choose(node, checked === true)}
      aria-label={selectNode(label)}
      className="mt-2 pointer-coarse:size-5"
      data-testid="node-select"
    />
  )
}

function paired(node: LinkedNode): boolean {
  return node.kind === "remote" && node.revoked_at === null
}

/** How the instances of `nodes` differ from the hub's Caudra, the first that does. */
function useSkew(nodes: LinkedNode[]): string | null {
  return useApp((state) => nodes.flatMap((node) => node.instances).map((instance) => versionSkew(instance, state.info?.version ?? null)).find((shown) => shown !== null) ?? null)
}

/** When the node paired, was last seen, and was revoked, as far as the hub knows. */
function history(node: LinkedNode): string {
  const told = [
    node.created_at !== null && `Paired ${formatTime(node.created_at)}`,
    !node.online && node.last_seen !== null && `Last seen ${formatTime(node.last_seen)}`,
    node.revoked_at !== null && `${REVOKED} ${formatTime(node.revoked_at)}`,
  ].filter((part) => part !== false)
  return told.join(" · ")
}

function Reach({ node }: { node: LinkedNode }) {
  if (node.revoked_at !== null) return <StatusPill size="sm" tone="error" icon={OctagonXIcon} label={REVOKED} title={`${REVOKED} ${formatTime(node.revoked_at)}`} />
  if (node.online) return <StatusPill size="sm" tone="ok" live label={ONLINE} />
  if (node.incompatible === true) return <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={NEEDS_UPDATE} title={NODE_INCOMPATIBLE} data-testid="node-incompatible" />
  return <StatusPill size="sm" icon={CloudOffIcon} label={OFFLINE} title={node.last_seen === null ? undefined : `Last seen ${formatTime(node.last_seen)}`} />
}

/** Since when the route was taken, beside how it runs. */
export function connectionText(route: Route): string {
  return `${routeDetail(route)}, since ${formatTime(route.since)}`
}

/** The labels of `node`'s instances' routes, each once. */
function nodeRouteLabels(node: LinkedNode): string[] {
  return [...new Set(node.instances.flatMap(({ route }) => (route ? [routeLabel(route)] : [])))]
}

function Instance({ node, instance }: { node: LinkedNode; instance: NodeInstance }) {
  const skew = useApp((state) => versionSkew(instance, state.info?.version ?? null))
  const tabs = useApp((state) => Object.values(state.statuses).filter((status) => status.held_by?.node === node.id && status.held_by.instance === instance.instance).length)
  return (
    <li className="flex flex-col gap-2 rounded-lg border p-2.5" data-testid="node-instance" data-instance-id={instance.instance}>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span className="font-medium">{PROCESS_KINDS[instance.process_kind]}</span>
        {instance.route && <StatusPill size="sm" label={routeLabel(instance.route)} title={routeDetail(instance.route)} data-testid="instance-route" />}
        {instance.policy.paused && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
        {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} />}
      </div>
      <DetailList>
        <DetailRow name="Process">PID {instance.pid}</DetailRow>
        <DetailRow name="Sessions">{count(tabs, "session")}</DetailRow>
        <DetailRow name="Version">Caudra {instance.app_version}</DetailRow>
        <DetailRow name="Linked">{formatTime(instance.linked_at)}</DetailRow>
        {instance.route && <DetailRow name="Connection" testId="node-connection">{connectionText(instance.route)}</DetailRow>}
      </DetailList>
      <Policy policy={instance.policy} />
    </li>
  )
}

function Processes({ nodes }: { nodes: LinkedNode[] }) {
  if (nodes.every((node) => node.instances.length === 0)) return null
  return (
    <DetailSection title="Processes" help={{ topic: "node" }}>
      <ul className="flex flex-col gap-2">
        {nodes.flatMap((node) => node.instances.map((instance) => <Instance key={`${node.id}/${instance.instance}`} node={node} instance={instance} />))}
      </ul>
    </DetailSection>
  )
}

function Policy({ policy }: { policy: NodePolicy }) {
  return (
    <DetailList testId="node-policy">
      <DetailRow name="Roots">{policy.roots.length ? policy.roots.join(", ") : "None"}</DetailRow>
      <DetailRow name="New sessions">{policy.allow_new_sessions ? "Allowed" : "Not allowed"}</DetailRow>
      <DetailRow name="Permission cap">{policy.max_permission_mode}</DetailRow>
      <DetailRow name="Services">{policy.services.length ? policy.services.join(", ") : "None"}</DetailRow>
    </DetailList>
  )
}

interface RenameProps {
  initial: string
  field: string
  testId: string
  save: (label: string) => Promise<boolean>
  done: () => void
}

function Rename({ initial, field, testId, save, done }: RenameProps) {
  const [label, setLabel] = useState(initial)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (await save(label)) done()
  }
  return (
    <form className="mt-2 flex gap-2" onSubmit={(event) => void submit(event)} data-testid={testId}>
      <Input value={label} onChange={(event) => setLabel(event.target.value)} aria-label={field} autoFocus />
      <Button size="sm" type="submit" disabled={label.trim() === ""}>
        Save
      </Button>
      <Button size="sm" type="button" variant="ghost" onClick={done}>
        Cancel
      </Button>
    </form>
  )
}

function Grants({ node }: { node: LinkedNode }) {
  const grant = useApp((state) => state.grantNode)
  const [busy, setBusy] = useState(false)
  const toggle = async (scope: NodeScope, granted: boolean) => {
    const scopes = granted ? [...node.scopes, scope] : node.scopes.filter((held) => held !== scope)
    setBusy(true)
    await grant(node.id, NODE_SCOPES.filter((known) => scopes.includes(known)))
    setBusy(false)
  }
  return (
    <DetailSection title="Grants" help={{ topic: "node-scopes" }}>
      <p className="text-sm text-muted-foreground">{GRANTS_DETAIL}</p>
      <ul className="flex flex-col" data-testid="node-grants">
        {NODE_SCOPES.map((scope) => (
          <li key={scope}>
            <label className="flex min-h-11 items-start gap-2 py-1 text-sm">
              <input
                type="checkbox"
                className="mt-1"
                checked={node.scopes.includes(scope)}
                disabled={busy}
                onChange={(event) => void toggle(scope, event.target.checked)}
                data-scope={scope}
              />
              <span className="flex flex-col">
                <span className="font-medium">{SCOPE_TEXT[scope].label}</span>
                <span className="text-muted-foreground">{SCOPE_TEXT[scope].detail}</span>
              </span>
            </label>
          </li>
        ))}
      </ul>
    </DetailSection>
  )
}

function RevokeNode({ node, ...props }: { node: LinkedNode } & Pick<ConfirmActionProps, "open" | "onOpenChange" | "children">) {
  const revoke = useApp((state) => state.revokeNode)
  return <ConfirmAction title={`Revoke ${node.label}?`} detail={REVOKE_DETAIL} confirm="Revoke" onConfirm={() => void revoke(node.id)} testId="confirm-revoke-node" {...props} />
}

function RemoveNode({ node, onRemoved, ...props }: { node: LinkedNode; onRemoved?: () => void } & Pick<ConfirmActionProps, "open" | "onOpenChange" | "children">) {
  const remove = useApp((state) => state.removeNode)
  const confirm = async () => {
    if (await remove(node.id)) onRemoved?.()
  }
  return <ConfirmAction title={`Remove ${node.label}?`} detail={REMOVE_DETAIL} confirm="Remove" onConfirm={() => void confirm()} testId="confirm-remove-node" {...props} />
}

/** How far the hub manages a paired node, with what that means on hover. */
function ManagementPill({ node }: { node: LinkedNode }) {
  const managed = management(node)
  if (managed === null) return null
  const { label, detail } = MANAGEMENT_TEXT[managed]
  return <StatusPill size="sm" tone={managed === "managed" ? "ok" : "muted"} label={label} title={detail} data-testid="node-management" />
}

/** A machine's quotas in one line, and why it needs its owner, when the hub read its accounts. */
function quotaOf(row: NodeProviderAccounts | undefined, skew: string | null) {
  return { summary: quotaSummary(row), reasons: attention(skew, row) }
}

function AttentionPill({ reasons }: { reasons: string[] }) {
  if (reasons.length === 0) return null
  return <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={NEEDS_ATTENTION} title={reasons.join(". ")} data-testid="node-attention" />
}

const CUSTOMIZE = "Icon and color…"
const AUTOMATIC = "Automatic"
const SWATCH = "flex min-h-11 min-w-11 cursor-pointer items-center justify-center rounded-md border px-2 text-sm hover:bg-accent has-checked:border-primary has-checked:bg-accent has-focus-visible:ring-2 has-focus-visible:ring-ring"

function Appearance({ node, name, close, restore }: { node: NodeId; name: string; close: () => void; restore: () => void }) {
  const { id, choice, automatic } = useMachineMark(node)
  const [draft, setDraft] = useState<MarkChoice>(choice)
  const [failed, setFailed] = useState(false)
  const group = useId()
  const shape = draft.shape ?? automatic.shape
  const hue = draft.color ? MACHINE_COLORS[draft.color] : automatic.hue
  const save = () => {
    try {
      saveMark(id, draft)
      close()
    } catch {
      setFailed(true)
    }
  }
  return (
    <Dialog open onOpenChange={open => { if (!open) close() }}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={event => {
        event.preventDefault()
        restore()
      }}>
        <DialogHeader>
          <DialogTitle>Machine icon and color</DialogTitle>
          <DialogDescription>Only this browser uses these choices.</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-4">
          <div className="flex items-center gap-2 font-medium wrap-anywhere"><MarkGlyph shape={shape} hue={hue} className="size-5" />{name}</div>
          <fieldset>
            <legend className="mb-1 text-sm font-medium">Icon</legend>
            <div className="flex flex-wrap gap-1">
              {[undefined, ...MACHINE_SHAPES].map(icon => (
                <label key={icon ?? AUTOMATIC} className={SWATCH} title={icon ?? AUTOMATIC}>
                  <input type="radio" name={`${group}-icon`} className="sr-only" aria-label={icon ?? AUTOMATIC} checked={draft.shape === icon} onChange={() => setDraft({ ...draft, shape: icon })} />
                  {icon ? <MarkGlyph shape={icon} hue={hue} className="size-5" /> : AUTOMATIC}
                </label>
              ))}
            </div>
          </fieldset>
          <fieldset>
            <legend className="mb-1 text-sm font-medium">Color</legend>
            <div className="flex flex-wrap gap-1">
              {[undefined, ...Object.keys(MACHINE_COLORS) as (keyof typeof MACHINE_COLORS)[]].map(color => (
                <label key={color ?? AUTOMATIC} className={SWATCH} title={color ?? AUTOMATIC}>
                  <input type="radio" name={`${group}-color`} className="sr-only" aria-label={color ?? AUTOMATIC} checked={draft.color === color} onChange={() => setDraft({ ...draft, color })} />
                  {color ? <MarkGlyph shape="circle" hue={MACHINE_COLORS[color]} className="size-6" /> : AUTOMATIC}
                </label>
              ))}
            </div>
          </fieldset>
          {failed && <p role="alert">This browser could not save the machine icon and color.</p>}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => setDraft({})}>Reset to automatic</Button>
          <Button variant="outline" onClick={close}>Cancel</Button>
          <Button onClick={save}>Save</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function MachineMenu({ node, name, actions }: { node: NodeId; name: string; actions: RowAction[] }) {
  const [editing, setEditing] = useState(false)
  const trigger = useRef<HTMLDivElement>(null)
  const customize = { label: CUSTOMIZE, icon: PaletteIcon, testId: "customize-machine", movesFocus: true, onSelect: () => setEditing(true) }
  return (
    <div ref={trigger}>
      <RowMenu label={nodeActions(name)} actions={[actions[0], customize, ...actions.slice(1)]} />
      {editing && <Appearance node={node} name={name} close={() => setEditing(false)} restore={() => trigger.current?.querySelector("button")?.focus()} />}
    </div>
  )
}

/** The server itself, by the name every device shows for it, with the
 * processes of its machine that link to it. */
function HubCard({ locals, providerAccounts, onOpen, selection }: { locals: LinkedNode[]; providerAccounts: NodeProviderAccounts | undefined; onOpen: () => void; selection?: NodeSelection }) {
  const name = useApp(hubName)
  const host = useApp((state) => state.info?.host ?? null)
  const renameHub = useApp((state) => state.renameHub)
  const hubId = useApp((state) => state.info?.node_id)
  const skew = useSkew(locals)
  const { summary, reasons } = quotaOf(providerAccounts, skew)
  const [renaming, setRenaming] = useState(false)
  const chosen = host !== null && host !== name
  const processes = localProcesses(locals)
  const instances = locals.flatMap((node) => node.instances)
  const transports = [...new Set(instances.flatMap(({ route }) => (route ? [TRANSPORTS[route.transport]] : [])))]
  const actions: RowAction[] = [
    { label: "Details…", icon: InfoIcon, onSelect: onOpen, movesFocus: true },
    ...(hubId ? [{ label: COPY_HUB_ID, icon: CopyIcon, onSelect: () => copy(hubId, HUB_ID), testId: "copy-hub-id" }] : []),
    { label: "Rename", icon: PencilIcon, onSelect: () => setRenaming(true), movesFocus: true, testId: "rename-hub" },
    ...(chosen ? [{ label: USE_HOST_NAME, icon: RotateCcwIcon, onSelect: () => void renameHub(null), testId: "reset-hub-name" }] : []),
  ]
  return (
    <ListCard
      icon={<MachineMark node={SELF_NODE} className="size-4" />}
      title={<span data-testid="hub-label">{name}</span>}
      onOpen={onOpen}
      leading={<SelectBox node={SELF_NODE} label={name} selection={selection} />}
      data-testid="hub-card"
      data-node-id={SELF_NODE}
      pills={
        <>
          <StatusPill size="sm" label={HUB} data-testid="hub-chip" />
          {transports.map((label) => <StatusPill key={label} size="sm" label={label} data-testid="hub-route" />)}
          {instances.some((instance) => instance.policy.paused) && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
          {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} data-testid="version-skew" />}
          <AttentionPill reasons={reasons} />
          <AttentionMark path={`node:${SELF_NODE}`} />
        </>
      }
      meta={
        <>
          {chosen ? `${HUB_DETAIL} · Host ${host}` : HUB_DETAIL}
          {processes && <span data-testid="hub-processes">{` · ${processes}`}</span>}
          {summary && <span className="basis-full" data-testid="node-quota">{summary}</span>}
        </>
      }
      menu={<MachineMenu node={SELF_NODE} name={name} actions={actions} />}
    >
      {renaming && <Rename initial={name} field="Server name" testId="rename-hub-form" save={renameHub} done={() => setRenaming(false)} />}
    </ListCard>
  )
}

function NodeCard({ node, providerAccounts, onOpen, selection }: { node: LinkedNode; providerAccounts: NodeProviderAccounts | undefined; onOpen: () => void; selection?: NodeSelection }) {
  const renameNode = useApp((state) => state.renameNode)
  const skew = useSkew([node])
  const { summary, reasons } = quotaOf(providerAccounts, skew)
  const [renaming, setRenaming] = useState(false)
  const [revoking, setRevoking] = useState(false)
  const [removing, setRemoving] = useState(false)
  const actions: RowAction[] = [
    { label: "Details…", icon: InfoIcon, onSelect: onOpen, movesFocus: true },
    { label: COPY_NODE_ID, icon: CopyIcon, onSelect: () => copy(node.id, NODE_ID), testId: "copy-node-id" },
    ...(paired(node)
      ? [
          { label: "Rename", icon: PencilIcon, onSelect: () => setRenaming(true), movesFocus: true, testId: "rename-node" },
          { label: "Remove…", icon: Trash2Icon, onSelect: () => setRemoving(true), destructive: true, movesFocus: true, testId: "remove-node" },
          { label: "Revoke…", icon: UnlinkIcon, onSelect: () => setRevoking(true), destructive: true, movesFocus: true, testId: "revoke-node" },
        ]
      : []),
  ]
  return (
    <ListCard
      icon={<MachineMark node={node.id} local={node.kind === "local"} className="size-4" />}
      title={<span data-testid="node-label">{node.label}</span>}
      onOpen={onOpen}
      leading={paired(node) && <SelectBox node={node.id} label={node.label} selection={selection} />}
      data-testid="node-card"
      data-node-id={node.id}
      pills={
        <>
          <Reach node={node} />
          {paired(node) && <ManagementPill node={node} />}
          {node.online && nodeRouteLabels(node).map((label) => <StatusPill key={label} size="sm" label={label} data-testid="node-route" />)}
          {node.instances.some((instance) => instance.policy.paused) && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
          {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} data-testid="version-skew" />}
          <AttentionPill reasons={reasons} />
          <AttentionMark path={`node:${node.id}`} />
        </>
      }
      meta={
        <>
          <span data-testid="node-sessions">
            {sessionCount(node)}
            {node.instances.length > 0 && ` · ${count(node.instances.length, "process", "processes")}`}
          </span>
          {summary && <span className="basis-full" data-testid="node-quota">{summary}</span>}
        </>
      }
      menu={<MachineMenu node={node.id} name={node.label} actions={actions} />}
    >
      {renaming && <Rename initial={node.label} field="Node name" testId="rename-node-form" save={(label) => renameNode(node.id, label)} done={() => setRenaming(false)} />}
      <RemoveNode node={node} open={removing} onOpenChange={setRemoving} />
      <RevokeNode node={node} open={revoking} onOpenChange={setRevoking} />
    </ListCard>
  )
}

/** Why the hub lists no nodes, or what it refused last: listing, renaming or granting. */
export function NodesProblem() {
  const listing = useApp((state) => state.nodeListing)
  const error = useApp((state) => state.nodesError)
  return (
    <>
      {listing?.kind === "unavailable" && (
        <Notice tone="warning" role="alert" data-testid="nodes-unavailable">
          <p className="font-medium">{NO_LINKING}</p>
          <p className="whitespace-pre-wrap">{listing.reason}</p>
        </Notice>
      )}
      {error && <Notice tone="danger" role="alert" data-testid="nodes-error">{error}</Notice>}
    </>
  )
}

/** The server's own card, then each paired node's, a page at a time, with its quotas from `providerAccounts`. `onOpen` shows a
 * machine's pages. With `selection`, each machine that can be chosen has a box, and the list shows only those matching
 * its search. */
export function NodeList({ providerAccounts, onOpen, selection }: { providerAccounts?: NodeProviderAccounts[] | null; onOpen: (node: NodeId) => void; selection?: NodeSelection }) {
  const listing = useApp((state) => state.nodeListing)
  const hub = useApp(hubName)
  const listed = listing?.kind === "listed" ? listing.nodes : []
  const locals = listed.filter((node) => node.kind === "local")
  const nodes = listed.filter((node) => node.kind !== "local")
  const query = selection?.query ?? ""
  const [page, setPage] = usePage(query)
  const shown = pageOf(matchingNodes(nodes, query), page)
  const hubShown = shown.page === 0 && matchingNodes([{ id: SELF_NODE, label: hub }], query).length > 0
  const providerAccountsOf = (node: NodeId) => providerAccounts?.find((row) => row.node === node)
  return (
    <div className="flex flex-col gap-3">
      <ul className="flex flex-col gap-2">
        {hubShown && <HubCard locals={locals} providerAccounts={providerAccountsOf(SELF_NODE)} onOpen={() => onOpen(SELF_NODE)} selection={selection} />}
        {shown.rows.map((node) => (
          <NodeCard key={node.id} node={node} providerAccounts={providerAccountsOf(node.id)} onOpen={() => onOpen(node.id)} selection={selection} />
        ))}
      </ul>
      <Pager page={shown.page} pages={shown.pages} onPage={setPage} label={NODE_PAGES} />
      <NodesProblem />
      {listing?.kind === "listed" && nodes.length === 0 && <EmptyState icon={NetworkIcon}>{NO_NODES}</EmptyState>}
    </div>
  )
}

/** A paired node's processes with their policies, what the hub grants it, its name, and its removal or
 * revocation. `onRemoved` runs once the hub took a removal. */
export function NodeOverview({ node, onRemoved }: { node: LinkedNode; onRemoved?: () => void }) {
  const renameNode = useApp((state) => state.renameNode)
  const [renaming, setRenaming] = useState(false)
  const managed = management(node)
  return (
    <div className="flex flex-col gap-5" data-testid="node-details">
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Reach node={node} />
          {paired(node) && <ManagementPill node={node} />}
        </div>
        <p className="text-sm text-muted-foreground">{history(node)}</p>
        <CopyValue icon={FingerprintIcon} value={node.id} what={NODE_ID} label={COPY_NODE_ID} testId="node-id" copyTestId="node-id-copy" />
        {paired(node) && managed !== null && <p className="text-sm text-muted-foreground">{MANAGEMENT_TEXT[managed].detail}</p>}
        {paired(node) && !renaming && (
          <Button size="sm" variant="outline" className="self-start" onClick={() => setRenaming(true)} data-testid="rename-node">
            <PencilIcon />
            Rename
          </Button>
        )}
        {renaming && <Rename initial={node.label} field="Node name" testId="rename-node-form" save={(label) => renameNode(node.id, label)} done={() => setRenaming(false)} />}
      </div>
      {paired(node) && <Grants node={node} />}
      {paired(node) && <NodeLimits node={node.id} managed={managed} />}
      <Processes nodes={[node]} />
      {paired(node) && (
        <section aria-label="Remove" className="flex flex-col items-start gap-2 border-t pt-4">
          <p className="text-sm text-muted-foreground">{REMOVE_DETAIL}</p>
          <RemoveNode node={node} onRemoved={onRemoved}>
            <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" data-testid="node-details-remove">
              <Trash2Icon />
              Remove
            </Button>
          </RemoveNode>
        </section>
      )}
      {paired(node) && (
        <section aria-label="Revoke" className="flex flex-col items-start gap-2 border-t pt-4">
          <p className="text-sm text-muted-foreground">{REVOKE_DETAIL}</p>
          <RevokeNode node={node}>
            <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" data-testid="node-details-revoke">
              <UnlinkIcon />
              Revoke
            </Button>
          </RevokeNode>
        </section>
      )}
    </div>
  )
}

/** The server itself: its name, and the processes of its machine that link to it. */
export function HubOverview() {
  const name = useApp(hubName)
  const host = useApp((state) => state.info?.host ?? null)
  const renameHub = useApp((state) => state.renameHub)
  const hubId = useApp((state) => state.info?.node_id)
  const locals = useApp(listedNodes).filter((node) => node.kind === "local")
  const [renaming, setRenaming] = useState(false)
  const chosen = host !== null && host !== name
  return (
    <div className="flex flex-col gap-5" data-testid="hub-details">
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <StatusPill size="sm" label={HUB} />
        </div>
        <p className="text-sm text-muted-foreground">{chosen ? `${HUB_DETAIL} · Host ${host}` : HUB_DETAIL}</p>
        {hubId && <CopyValue icon={FingerprintIcon} value={hubId} what={HUB_ID} label={COPY_HUB_ID} testId="hub-id" copyTestId="hub-id-copy" />}
        {!renaming && (
          <div className="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" onClick={() => setRenaming(true)} data-testid="rename-hub">
              <PencilIcon />
              Rename
            </Button>
            {chosen && (
              <Button size="sm" variant="ghost" onClick={() => void renameHub(null)} data-testid="reset-hub-name">
                <RotateCcwIcon />
                {USE_HOST_NAME}
              </Button>
            )}
          </div>
        )}
        {renaming && <Rename initial={name} field="Server name" testId="rename-hub-form" save={renameHub} done={() => setRenaming(false)} />}
      </div>
      <NodeLimits node={SELF_NODE} managed={null} />
      {localProcesses(locals) !== null && <p className="text-sm text-muted-foreground">{LOCAL_PROCESSES_DETAIL}</p>}
      <Processes nodes={locals} />
    </div>
  )
}
