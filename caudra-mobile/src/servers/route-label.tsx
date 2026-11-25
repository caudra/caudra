import { useState } from "react"
import { Pressable, Text, View } from "react-native"
import { useStore } from "zustand"

import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import type { ServerConnection } from "~/servers/connection"
import { socketTransports } from "~/servers/quic"
import type { SocketTransport } from "~/servers/quic-sockets"
import { directVia, PROTOCOLS, REACH_TEXT, routeLabel, routeTitle, socketHost, socketTransport, type Route } from "~/servers/route"

const TITLE = "Connection"
const ROUTE = "Route"
const VIA = "Via"
const ADDRESS = "Address"
const PROTOCOL = "Protocol"
export const RECONNECT = "Reconnect"

function Detail({ name, value }: { name: string; value: string }) {
  return (
    <View className="gap-0.5">
      <Text className="text-xs text-muted-foreground">{name}</Text>
      <Text selectable className="text-sm text-foreground">{value}</Text>
    </View>
  )
}

/** How the phone reaches the server: the address, what its sockets run over, and whether a closer address may exist, with a way to pick the route again. */
function RouteSheet({ route, transport, reconnect, onClose }: { route: Route; transport: SocketTransport | undefined; reconnect: () => Promise<void>; onClose: () => void }) {
  const [reconnecting, setReconnecting] = useState(false)
  const via = directVia(transport)
  const reach = via !== null && route.reach === "relay-only" ? "closest" : route.reach
  return (
    <BottomSheet testID="route-sheet" visible onClose={onClose} header={<SheetTitle>{TITLE}</SheetTitle>}>
      <Detail name={ROUTE} value={routeLabel(route, transport)} />
      {via && <Detail name={VIA} value={via} />}
      <Detail name={ADDRESS} value={route.url} />
      {transport && <Detail name={PROTOCOL} value={PROTOCOLS[transport]} />}
      <Text testID="route-reach" className="text-sm text-muted-foreground">{REACH_TEXT[reach]}</Text>
      <Button testID="route-reconnect" label={RECONNECT} icon={icons.refresh} busy={reconnecting} onPress={() => {
        setReconnecting(true)
        void reconnect().finally(onClose)
      }} />
    </BottomSheet>
  )
}

/** How the phone reaches `connection`'s server, such as LAN, Tailscale · QUIC, Relay · QUIC or Direct · QUIC, which opens the details when tapped. */
export function RouteLabel({ connection }: { connection: Pick<ServerConnection, "route" | "nearbyHost" | "reconnect"> }) {
  const route = useStore(connection.route)
  const nearbyHost = useStore(connection.nearbyHost)
  const heard = useStore(socketTransports, (transports) => (route === null ? undefined : transports[socketHost(route.url, nearbyHost)]))
  const [open, setOpen] = useState(false)
  if (route === null) return null
  const transport = socketTransport(route.url, nearbyHost, heard)
  const title = routeTitle(route, transport)
  return (
    <>
      <Pressable testID="route-label" accessibilityRole="button" accessibilityLabel={`${TITLE}: ${title}`} onPress={() => setOpen(true)} className="min-h-8 justify-center rounded-md border border-border px-2">
        <Text className="text-xs text-muted-foreground">{title}</Text>
      </Pressable>
      {open && <RouteSheet route={route} transport={transport} reconnect={connection.reconnect} onClose={() => setOpen(false)} />}
    </>
  )
}
