import { useState, type ReactElement } from "react"
import { Pressable, Text, View } from "react-native"
import { useStore } from "zustand"
import { createStore } from "zustand/vanilla"

import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Button } from "~/ui/button"
import type { HeaderSubtitle } from "~/ui/header-title-button"
import { icons } from "~/ui/icons"
import type { ServerConnection } from "~/servers/connection"
import { socketTransports } from "~/servers/quic"
import type { SocketTransport } from "~/servers/quic-sockets"
import { directVia, PROTOCOLS, REACH_TEXT, routeLabel, routeTitle, socketHost, socketTransport, type Route } from "~/servers/route"

export const CONNECTION = "Connection"
const ROUTE = "Route"
const VIA = "Via"
const ADDRESS = "Address"
const PROTOCOL = "Protocol"
export const RECONNECT = "Reconnect"
const NO_ROUTE = createStore<Route | null>(() => null)
const NO_HOST = createStore<string | null>(() => null)

export type RoutedConnection = Pick<ServerConnection, "route" | "nearbyHost" | "reconnect">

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
    <BottomSheet testID="route-sheet" visible onClose={onClose} header={<SheetTitle>{CONNECTION}</SheetTitle>}>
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

export interface RouteSheetHandle {
  /** How the phone reaches the server, such as LAN, Tailscale · QUIC, Relay · QUIC or Direct · QUIC, null before it picked an address. */
  title: string | null
  open: () => void
  /** The details sheet while open, for the caller to render. */
  sheet: ReactElement | null
}

/** The route to `connection`'s server and its details sheet. */
export function useRouteSheet(connection: RoutedConnection | null): RouteSheetHandle {
  const route = useStore(connection?.route ?? NO_ROUTE)
  const nearbyHost = useStore(connection?.nearbyHost ?? NO_HOST)
  const heard = useStore(socketTransports, (transports) => (route === null ? undefined : transports[socketHost(route.url, nearbyHost)]))
  const [shown, setShown] = useState(false)
  if (route === null || connection === null) return { title: null, open: () => undefined, sheet: null }
  const transport = socketTransport(route.url, nearbyHost, heard)
  return {
    title: routeTitle(route, transport),
    open: () => setShown(true),
    sheet: shown ? <RouteSheet route={route} transport={transport} reconnect={connection.reconnect} onClose={() => setShown(false)} /> : null,
  }
}

/** The route as a header's subtitle, which opens the details, none before the app picked an address. */
export function routeSubtitle({ title, open }: RouteSheetHandle): HeaderSubtitle | undefined {
  return title === null ? undefined : { text: title, label: CONNECTION, testID: "route-subtitle", onPress: open }
}

/** The route to `connection`'s server as a chip, which opens the details when tapped. */
export function RouteLabel({ connection }: { connection: RoutedConnection }) {
  const { title, open, sheet } = useRouteSheet(connection)
  if (title === null) return null
  return (
    <>
      <Pressable testID="route-label" accessibilityRole="button" accessibilityLabel={`${CONNECTION}: ${title}`} onPress={open} className="min-h-8 justify-center rounded-md border border-border px-2">
        <Text className="text-xs text-muted-foreground">{title}</Text>
      </Pressable>
      {sheet}
    </>
  )
}
