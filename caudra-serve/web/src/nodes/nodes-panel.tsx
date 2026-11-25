import { useEffect, useState, type FormEvent } from "react"
import { CircleAlertIcon, CloudOffIcon, InfoIcon, NetworkIcon, OctagonXIcon, PauseIcon, PencilIcon, RotateCcwIcon, ServerIcon, UnlinkIcon } from "lucide-react"

import { ConfirmAction, DangerZone, type ConfirmActionProps } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { PanelHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetFooter } from "#web/components/ui/sheet"
import type { PanelSheet } from "#web/devices/devices-panel"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { formatTime } from "@/devices/text"
import { NO_LINKING, NODE_SCOPES, PROCESS_KINDS, type LinkedNode, type NodeInstance, type NodePolicy, type NodeScope } from "@/nodes/api"
import { routeDetail, routeLabel, TRANSPORTS, type Route } from "@/lib/route"
import { PairDialog } from "#web/nodes/pair-dialog"
import { hubName, localProcesses, OFFLINE, ONLINE, PAUSED, sessionCount, useApp } from "@/store"

export const NODES_DETAIL = "This server and the Caudra processes linked to it. Their sessions show here."
export const NO_NODES = "No other machine is paired. Pair one to work with its sessions here."
export const HUB = "Hub"
export const HUB_DETAIL = "The server this page talks to"
export const LOCAL_PROCESSES_DETAIL = "Caudra processes on this machine that share the server's state directory. They link without pairing."
export const USE_HOST_NAME = "Use host name"
export { OFFLINE, ONLINE, PAUSED }
export const REVOKED = "Revoked"
export const REVOKE_DETAIL =
  "Its links and sockets close, and it cannot link again, even with a new invitation. Its sessions keep running where it runs."
export const GRANTS_DETAIL = "What this server may use on the node. The node's own [link] settings can still narrow it."
export const SCOPE_TEXT: Record<NodeScope, { label: string; detail: string }> = {
  sessions: { label: "Sessions", detail: "Open, start and attach to its sessions" },
  workbench: { label: "Workbench", detail: "Its files, changes and search" },
  terminal: { label: "Terminals", detail: "Open and type into its terminals" },
  browser: { label: "Browser", detail: "View and drive its browser" },
  mail: { label: "Messaging", detail: "Its agents send and receive mail here" },
  "mail:wake": { label: "Agent wake", detail: "Start its persistent agents when mail waits for them" },
  memory: { label: "Memory", detail: "Sync the global memory collections shared with it" },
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
    <DetailSection title="Processes">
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
    <DetailSection title="Grants">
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

/** The server itself, by the name every device shows for it, with the
 * processes of its machine that link to it. */
function HubCard({ locals, onDetails }: { locals: LinkedNode[]; onDetails: () => void }) {
  const name = useApp(hubName)
  const host = useApp((state) => state.info?.host ?? null)
  const renameHub = useApp((state) => state.renameHub)
  const skew = useSkew(locals)
  const [renaming, setRenaming] = useState(false)
  const chosen = host !== null && host !== name
  const processes = localProcesses(locals)
  const instances = locals.flatMap((node) => node.instances)
  const transports = [...new Set(instances.flatMap(({ route }) => (route ? [TRANSPORTS[route.transport]] : [])))]
  const actions: RowAction[] = [
    ...(processes ? [{ label: "Details…", icon: InfoIcon, onSelect: onDetails, movesFocus: true }] : []),
    { label: "Rename", icon: PencilIcon, onSelect: () => setRenaming(true), movesFocus: true, testId: "rename-hub" },
    ...(chosen ? [{ label: USE_HOST_NAME, icon: RotateCcwIcon, onSelect: () => void renameHub(null), testId: "reset-hub-name" }] : []),
  ]
  return (
    <ListCard
      icon={ServerIcon}
      title={<span data-testid="hub-label">{name}</span>}
      onOpen={processes ? onDetails : undefined}
      data-testid="hub-card"
      pills={
        <>
          <StatusPill size="sm" label={HUB} data-testid="hub-chip" />
          {transports.map((label) => <StatusPill key={label} size="sm" label={label} data-testid="hub-route" />)}
          {instances.some((instance) => instance.policy.paused) && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
          {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} data-testid="version-skew" />}
        </>
      }
      meta={
        <>
          {chosen ? `${HUB_DETAIL} · Host ${host}` : HUB_DETAIL}
          {processes && <span data-testid="hub-processes">{` · ${processes}`}</span>}
        </>
      }
      menu={<RowMenu label={nodeActions(name)} actions={actions} />}
    >
      {renaming && <Rename initial={name} field="Server name" testId="rename-hub-form" save={renameHub} done={() => setRenaming(false)} />}
    </ListCard>
  )
}

function NodeCard({ node, onDetails }: { node: LinkedNode; onDetails: () => void }) {
  const renameNode = useApp((state) => state.renameNode)
  const skew = useSkew([node])
  const [renaming, setRenaming] = useState(false)
  const [revoking, setRevoking] = useState(false)
  const actions: RowAction[] = [
    { label: "Details…", icon: InfoIcon, onSelect: onDetails, movesFocus: true },
    ...(paired(node)
      ? [
          { label: "Rename", icon: PencilIcon, onSelect: () => setRenaming(true), movesFocus: true, testId: "rename-node" },
          { label: "Revoke…", icon: UnlinkIcon, onSelect: () => setRevoking(true), destructive: true, movesFocus: true, testId: "revoke-node" },
        ]
      : []),
  ]
  return (
    <ListCard
      icon={NetworkIcon}
      title={<span data-testid="node-label">{node.label}</span>}
      onOpen={onDetails}
      data-testid="node-card"
      data-node-id={node.id}
      pills={
        <>
          <Reach node={node} />
          {node.online && nodeRouteLabels(node).map((label) => <StatusPill key={label} size="sm" label={label} data-testid="node-route" />)}
          {node.instances.some((instance) => instance.policy.paused) && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
          {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} data-testid="version-skew" />}
        </>
      }
      meta={
        <span data-testid="node-sessions">
          {sessionCount(node)}
          {node.instances.length > 0 && ` · ${count(node.instances.length, "process", "processes")}`}
        </span>
      }
      menu={<RowMenu label={nodeActions(node.label)} actions={actions} />}
    >
      {renaming && <Rename initial={node.label} field="Node name" testId="rename-node-form" save={(label) => renameNode(node.id, label)} done={() => setRenaming(false)} />}
      <RevokeNode node={node} open={revoking} onOpenChange={setRevoking} />
    </ListCard>
  )
}

/** A node's processes with their policies, what the hub grants it, and its revocation. */
function NodeDetails({ node, onOpenChange }: { node: LinkedNode | undefined; onOpenChange: (open: boolean) => void }) {
  const returnFocus = useFocusReturn(node !== undefined)
  return (
    <Dialog open={node !== undefined} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="node-details">
        {node && (
          <>
            <DialogHeader>
              <div className="flex flex-wrap items-center gap-2">
                <DialogTitle>{node.label}</DialogTitle>
                <Reach node={node} />
              </div>
              <DialogDescription>{history(node)}</DialogDescription>
            </DialogHeader>
            <DialogBody className="flex flex-col gap-5">
              {paired(node) && <Grants node={node} />}
              <Processes nodes={[node]} />
            </DialogBody>
            <DangerZone>
              {paired(node) && (
                <RevokeNode node={node}>
                  <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" data-testid="node-details-revoke">
                    <UnlinkIcon />
                    Revoke
                  </Button>
                </RevokeNode>
              )}
            </DangerZone>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}

/** The processes of the server's own machine that link to it. */
function HubDetails({ locals, open, onOpenChange }: { locals: LinkedNode[]; open: boolean; onOpenChange: (open: boolean) => void }) {
  const name = useApp(hubName)
  const returnFocus = useFocusReturn(open)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="hub-details">
        <DialogHeader>
          <div className="flex flex-wrap items-center gap-2">
            <DialogTitle>{name}</DialogTitle>
            <StatusPill size="sm" label={HUB} />
          </div>
          <DialogDescription>{LOCAL_PROCESSES_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          <Processes nodes={locals} />
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}

export function NodeList() {
  const listing = useApp((state) => state.nodeListing)
  const error = useApp((state) => state.nodesError)
  const [shown, setShown] = useState<string | null>(null)
  const [hubShown, setHubShown] = useState(false)
  const listed = listing?.kind === "listed" ? listing.nodes : []
  const locals = listed.filter((node) => node.kind === "local")
  const nodes = listed.filter((node) => node.kind !== "local")
  return (
    <SheetBody className="flex flex-col gap-3">
      <ul className="flex flex-col gap-2">
        <HubCard locals={locals} onDetails={() => setHubShown(true)} />
        {nodes.map((node) => (
          <NodeCard key={node.id} node={node} onDetails={() => setShown(node.id)} />
        ))}
      </ul>
      {listing?.kind === "unavailable" && (
        <Notice tone="warning" role="alert" data-testid="nodes-unavailable">
          <p className="font-medium">{NO_LINKING}</p>
          <p className="whitespace-pre-wrap">{listing.reason}</p>
        </Notice>
      )}
      {error && <Notice tone="danger" role="alert" data-testid="nodes-error">{error}</Notice>}
      {listing?.kind === "listed" && nodes.length === 0 && <EmptyState icon={NetworkIcon}>{NO_NODES}</EmptyState>}
      <NodeDetails node={nodes.find((node) => node.id === shown)} onOpenChange={(open) => { if (!open) setShown(null) }} />
      <HubDetails locals={locals} open={hubShown && localProcesses(locals) !== null} onOpenChange={setHubShown} />
    </SheetBody>
  )
}

/** The nodes linked to the server, read fresh each time it opens. */
export function NodesPanel({ open, onOpenChange, onCloseAutoFocus }: PanelSheet) {
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    if (open) void refresh()
  }, [open, refresh])
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <PanelHeader title="Nodes" topic="nodes" description={NODES_DETAIL} />
        <NodeList />
        <SheetFooter>
          <PairDialog />
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}
