import { useState, type ReactNode } from "react"
import { Text, View } from "react-native"

import { ROUTE_PATHS, routeLabel } from "@/lib/route"
import { NO_LINKING, PROCESS_KINDS, type LinkedNode } from "@/nodes/api"
import { hubName, OFFLINE, ONLINE, PAUSED, REVOKED, useApp } from "@/store"
import { RENAME_SERVER, SERVER_NAME_LABEL } from "~/servers/rename-server"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { NameSheet } from "~/ui/name-sheet"
import { StatusPill } from "~/ui/status-pill"

export const LINKED_MACHINES = "Linked machines"
export const LINKED_MACHINES_DETAIL = "Caudra processes linked to this server. Pair one from the web page."
export const HUB = "Hub"
export const SHARED_NAME = "Every device signed in to this server sees this name."
export const USE_HOST_NAME = "Use host name"
export const RENAME_MACHINE = "Rename machine"
export const MACHINE_NAME_LABEL = "Machine name"
export const NO_LINKED_MACHINES = "No machine is linked to this server."
export const LOADING_MACHINES = "Loading linked machines…"

function Reach({ node }: { node: LinkedNode }) {
  if (node.revoked_at !== null) return <StatusPill tone="error" label={REVOKED} />
  return node.online ? <StatusPill tone="ok" label={ONLINE} /> : <StatusPill label={OFFLINE} tone="muted" />
}

function renameLabel(name: string): string {
  return `Rename ${name}`
}

/** A machine's name with its pills, and Rename when `onRename` is given. */
function Heading({ testID, name, onRename, children }: { testID: string; name: string; onRename?: () => void; children: ReactNode }) {
  return (
    <View className="flex-row items-center gap-2">
      <View className="flex-1 flex-row flex-wrap items-center gap-2">
        <Text className="text-base font-medium text-foreground">{name}</Text>
        {children}
      </View>
      {onRename && <IconButton testID={`${testID}-rename`} icon={icons.rename} size="sm" label={renameLabel(name)} onPress={onRename} />}
    </View>
  )
}

/** The server itself, by the name every device shows for it. */
function HubRow() {
  const name = useApp(hubName)
  const host = useApp((state) => state.info?.host ?? null)
  const error = useApp((state) => state.nodesError)
  const renameHub = useApp((state) => state.renameHub)
  const [renaming, setRenaming] = useState(false)
  return (
    <View testID="node-hub" className="border-b border-border py-3">
      <Heading testID="node-hub" name={name} onRename={() => setRenaming(true)}>
        <StatusPill label={HUB} tone="muted" />
      </Heading>
      {renaming && (
        <NameSheet
          testID="rename-hub"
          ids="hub-name"
          title={RENAME_SERVER}
          detail={SHARED_NAME}
          field={SERVER_NAME_LABEL}
          initial={name}
          onSave={renameHub}
          reset={host !== null && host !== name ? { label: USE_HOST_NAME, onReset: () => renameHub(null) } : undefined}
          error={error}
          onClose={() => setRenaming(false)}
        />
      )}
    </View>
  )
}

function MachineRow({ node }: { node: LinkedNode }) {
  const error = useApp((state) => state.nodesError)
  const renameNode = useApp((state) => state.renameNode)
  const [renaming, setRenaming] = useState(false)
  const renamable = node.kind === "remote" && node.revoked_at === null
  return (
    <View testID={`node-${node.id}`} className="gap-1.5 border-b border-border py-3">
      <Heading testID={`node-${node.id}`} name={node.label} onRename={renamable ? () => setRenaming(true) : undefined}>
        {node.kind === "local" && <StatusPill label={ROUTE_PATHS.local} tone="muted" />}
        <Reach node={node} />
        {node.instances.some(({ policy }) => policy.paused) && <StatusPill tone="warn" label={PAUSED} />}
      </Heading>
      {node.online &&
        node.instances.map(({ instance, process_kind, route }) => (
          <View key={instance} testID="node-instance" className="flex-row flex-wrap items-center gap-2">
            <Text className="text-sm text-foreground">{PROCESS_KINDS[process_kind]}</Text>
            {route && <StatusPill testID="instance-route" label={routeLabel(route)} tone="muted" />}
          </View>
        ))}
      {renaming && (
        <NameSheet
          testID={`rename-node-${node.id}`}
          ids="node-name"
          title={RENAME_MACHINE}
          detail={SHARED_NAME}
          field={MACHINE_NAME_LABEL}
          initial={node.label}
          onSave={(label) => renameNode(node.id, label)}
          error={error}
          onClose={() => setRenaming(false)}
        />
      )}
    </View>
  )
}

/** The server shown, then the processes linked to it, each online one with how it reaches the server. The server and paired machines can be renamed for every device. */
export function LinkedMachines() {
  const listing = useApp((state) => state.nodeListing)
  const error = useApp((state) => state.nodesError)
  return (
    <View testID="linked-machines" className="gap-1">
      <Text accessibilityRole="header" className="text-sm font-medium text-foreground">{LINKED_MACHINES}</Text>
      <Text className="text-sm text-muted-foreground">{LINKED_MACHINES_DETAIL}</Text>
      {error && <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>}
      {listing === null && error === null && <Text className="text-muted-foreground">{LOADING_MACHINES}</Text>}
      {listing?.kind === "unavailable" && (
        <Text accessibilityRole="alert" className="text-sm text-muted-foreground">{`${NO_LINKING} ${listing.reason}`}</Text>
      )}
      <HubRow />
      {listing?.kind === "listed" && listing.nodes.length === 0 && <Text className="text-sm text-muted-foreground">{NO_LINKED_MACHINES}</Text>}
      {listing?.kind === "listed" && listing.nodes.map((node) => <MachineRow key={node.id} node={node} />)}
    </View>
  )
}
