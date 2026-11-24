import { Pressable, Text, View } from "react-native"

import { byKind, pairedKind, type Address, type AddressKind } from "~/servers/address"
import type { ServerRecord } from "~/servers/registry"
import { copyText } from "~/ui/clipboard"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const ADDRESSES = "Addresses"
export const IN_USE = "In use"
export const LAST_USED = "Last used"
export const COPY_ADDRESS = "copy"
export const KIND_LABELS: Record<AddressKind, string> = { direct: "Direct", tailscale: "Tailscale", connect: "caudra connect" }

/** `server`'s addresses, with the one that last answered where the server never listed it, such as a loopback address. */
function known({ addresses, lastWorking }: ServerRecord): Address[] {
  if (lastWorking === null || addresses.some(({ url }) => url === lastWorking)) return addresses
  return [...addresses, { kind: pairedKind(lastWorking), url: lastWorking }]
}

/** Where the phone may reach `server`, its own and those a merge added, each copied with a tap. The address that last answered is marked in use while `reached`. */
export function AddressList({ server, reached }: { server: ServerRecord; reached: boolean }) {
  const addresses = byKind(known(server))
  if (addresses.length === 0) return null
  return (
    <View className="gap-1">
      <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">{ADDRESSES}</Text>
      {addresses.map(({ kind, url }, index) => {
        const host = new URL(url).host
        const mark = url === server.lastWorking ? (reached ? IN_USE : LAST_USED) : null
        return (
          <Pressable
            key={url}
            testID={`server-address-${server.id}-${index}`}
            accessibilityRole="button"
            accessibilityLabel={[KIND_LABELS[kind], host, mark, COPY_ADDRESS].filter(Boolean).join(", ")}
            onPress={() => void copyText(url)}
            className="min-h-11 flex-row items-center gap-2 rounded-md active:bg-muted"
          >
            <View className="min-w-0 flex-1">
              <Text className="text-xs text-muted-foreground">{KIND_LABELS[kind]}</Text>
              <Text numberOfLines={1} ellipsizeMode="middle" className="font-mono text-sm text-foreground">{host}</Text>
            </View>
            {mark && <Text className={`rounded-full px-2 py-0.5 text-xs ${mark === IN_USE ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground"}`}>{mark}</Text>}
            <Icon icon={icons.copy} size="sm" className="text-muted-foreground" />
          </Pressable>
        )
      })}
    </View>
  )
}
