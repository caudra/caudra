import { useEffect, useState } from "react"
import { Alert, Pressable, RefreshControl, ScrollView, Text, View } from "react-native"

import type { Device } from "@/devices/api"
import { formatTime, lastUsed, NOT_SAVED, pushText, UNSAVED_SIGN_OUTS } from "@/devices/text"
import { lastRouteLabel, routesLabel } from "@/lib/route"
import { useApp } from "@/store"
import { LinkedMachines } from "~/servers/linked-machines"
import { SIGN_OUT } from "~/servers/sign-out"
import { Pill } from "~/ui/pill"

export const DEVICES_DETAIL = "The devices signed in to this server. Pair a new one from the web page. Sign this phone out under Settings."
export const THIS_DEVICE = "This device"
export const RETRY = "Retry"
export const LOADING_DEVICES = "Loading devices…"
export const SIGN_OUT_DEVICE_DETAIL = "It needs a new sign-in link to reach this server again."
const CANCEL = "Cancel"
const SIGNED_IN = "Signed in"
const LAST_USED = "Last used"
const EXPIRES = "Expires"

export function signOutTitle(label: string): string {
  return `${SIGN_OUT} ${label}?`
}

function confirmDeviceSignOut(label: string, signOut: () => void) {
  Alert.alert(signOutTitle(label), SIGN_OUT_DEVICE_DETAIL, [
    { text: CANCEL, style: "cancel" },
    { text: SIGN_OUT, style: "destructive", onPress: signOut },
  ])
}

function DeviceRow({ device }: { device: Device }) {
  const signOut = useApp((state) => state.signOutDevice)
  const routes = device.routes ?? []
  const online = device.unsaved_sign_out === null && routes.length > 0
  return (
    <View testID={`device-${device.id}`} className="flex-row items-start gap-3 border-b border-border py-3">
      <View className="min-w-0 flex-1 gap-0.5">
        <View className="flex-row flex-wrap items-center gap-2">
          <Text className="text-base font-medium text-foreground">{device.label}</Text>
          {device.current && <Pill testID="this-device" label={THIS_DEVICE} />}
          {online && <Pill testID="device-routes" tone="ok" label={routesLabel(routes)} />}
        </View>
        <Text className="text-xs text-muted-foreground">{SIGNED_IN} {formatTime(device.created_at)}</Text>
        {device.unsaved_sign_out ? (
          <Text className="text-xs text-destructive">{NOT_SAVED}</Text>
        ) : (
          <>
            <Text className="text-xs text-muted-foreground">{LAST_USED} {lastUsed(device.last_seen, Date.now())}</Text>
            {!online && device.last_route && <Text testID="device-last-route" className="text-xs text-muted-foreground">{lastRouteLabel(device.last_route)}</Text>}
            <Text className="text-xs text-muted-foreground">{EXPIRES} {formatTime(device.expires_at)}</Text>
            {device.push && <Text className="text-xs text-muted-foreground">{pushText(device.push)}</Text>}
          </>
        )}
      </View>
      {device.unsaved_sign_out ? (
        <Pressable testID={`device-retry-${device.id}`} accessibilityRole="button" onPress={() => void signOut(device.id)} className="min-h-11 justify-center rounded-md border border-border px-3">
          <Text className="text-sm text-foreground">{RETRY}</Text>
        </Pressable>
      ) : (
        !device.current && (
          <Pressable
            testID={`device-sign-out-${device.id}`}
            accessibilityRole="button"
            accessibilityLabel={signOutTitle(device.label)}
            onPress={() => confirmDeviceSignOut(device.label, () => void signOut(device.id))}
            className="min-h-11 justify-center rounded-md border border-border px-3"
          >
            <Text className="text-sm text-destructive">{SIGN_OUT}</Text>
          </Pressable>
        )
      )}
    </View>
  )
}

/** The devices signed in to the server shown, each but this phone with Sign out, and the machines linked to it, listed fresh each time it opens. */
export function Devices() {
  const devices = useApp((state) => state.devices)
  const error = useApp((state) => state.devicesError)
  const refresh = useApp((state) => state.refreshDevices)
  const refreshNodes = useApp((state) => state.refreshNodes)
  const [refreshing, setRefreshing] = useState(false)
  const notSaved = devices?.find((device) => device.unsaved_sign_out !== null)?.unsaved_sign_out

  useEffect(() => {
    void refresh()
    void refreshNodes()
  }, [refresh, refreshNodes])

  async function pull() {
    setRefreshing(true)
    try {
      await Promise.all([refresh(), refreshNodes()])
    } finally {
      setRefreshing(false)
    }
  }

  return (
    <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-3 p-4 pb-12" refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void pull()} />}>
      <Text className="text-sm text-muted-foreground">{DEVICES_DETAIL}</Text>
      {notSaved && <Text accessibilityRole="alert" className="text-sm text-destructive">{UNSAVED_SIGN_OUTS[notSaved]}</Text>}
      {error && <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>}
      {devices === null && error === null && <Text className="text-muted-foreground">{LOADING_DEVICES}</Text>}
      <View>
        {devices?.map((device) => <DeviceRow key={device.id} device={device} />)}
      </View>
      <LinkedMachines />
    </ScrollView>
  )
}
