import { Text, View } from "react-native"

import { ROUTE_PATHS, routeLabel } from "@/lib/route"
import { NO_LINKING, PROCESS_KINDS, type LinkedNode } from "@/nodes/api"
import { OFFLINE, ONLINE, PAUSED, REVOKED, useApp } from "@/store"
import { StatusPill } from "~/ui/status-pill"

export const LINKED_MACHINES = "Linked machines"
export const LINKED_MACHINES_DETAIL = "Caudra processes linked to this server. Pair or change one from the web page."
export const NO_LINKED_MACHINES = "No machine is linked to this server."
export const LOADING_MACHINES = "Loading linked machines…"

function Reach({ node }: { node: LinkedNode }) {
  if (node.revoked_at !== null) return <StatusPill tone="error" label={REVOKED} />
  return node.online ? <StatusPill tone="ok" label={ONLINE} /> : <StatusPill label={OFFLINE} tone="muted" />
}

function MachineRow({ node }: { node: LinkedNode }) {
  return (
    <View testID={`node-${node.id}`} className="gap-1.5 border-b border-border py-3">
      <View className="flex-row flex-wrap items-center gap-2">
        <Text className="text-base font-medium text-foreground">{node.label}</Text>
        {node.kind === "local" && <StatusPill label={ROUTE_PATHS.local} tone="muted" />}
        <Reach node={node} />
        {node.instances.some(({ policy }) => policy.paused) && <StatusPill tone="warn" label={PAUSED} />}
      </View>
      {node.online &&
        node.instances.map(({ instance, process_kind, route }) => (
          <View key={instance} testID="node-instance" className="flex-row flex-wrap items-center gap-2">
            <Text className="text-sm text-foreground">{PROCESS_KINDS[process_kind]}</Text>
            {route && <StatusPill testID="instance-route" label={routeLabel(route)} tone="muted" />}
          </View>
        ))}
    </View>
  )
}

/** The processes linked to the server shown, read only, each online one with how it reaches the server. */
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
      {listing?.kind === "listed" && listing.nodes.length === 0 && <Text className="text-sm text-muted-foreground">{NO_LINKED_MACHINES}</Text>}
      {listing?.kind === "listed" && listing.nodes.map((node) => <MachineRow key={node.id} node={node} />)}
    </View>
  )
}
