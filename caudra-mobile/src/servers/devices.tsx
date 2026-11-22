import { useEffect, useState } from "react"
import { ActivityIndicator, RefreshControl, ScrollView, Text, View } from "react-native"

import type { Device } from "@/devices/api"
import { formatTime, lastUsed, NOT_SAVED, pushText, UNSAVED_SIGN_OUTS } from "@/devices/text"
import { useApp } from "@/store"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { SIGN_OUT } from "~/servers/sign-out"
import { ActionMenu } from "~/ui/action-menu"
import { Button } from "~/ui/button"
import { confirmAction } from "~/ui/confirm-action"
import { DetailRow } from "~/ui/detail-row"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { StatusPill } from "~/ui/status-pill"
import { MotionView, ROW_MOTION } from "~/ui/motion"
import { useBottomInset } from "~/ui/bottom-inset"

export const DEVICES_DETAIL = "The devices signed in to this server. Pair a new one from the web page."
export const THIS_DEVICE = "This device"
export const RETRY = "Retry"
export const NO_DEVICES = "No devices are signed in."
export const SIGN_OUT_DEVICE_DETAIL = "It needs a new sign-in link to reach this server again."
const DETAILS = "Details"
const MORE_FOR = "More for"
const SIGNED_IN = "Signed in"
const LAST_USED = "Last used"
const EXPIRES = "Expires"
const PUSH = "Push"

export function signOutTitle(label: string): string {
  return `${SIGN_OUT} ${label}?`
}

function confirmDeviceSignOut(label: string, signOut: () => void) {
  confirmAction(signOutTitle(label), SIGN_OUT_DEVICE_DETAIL, SIGN_OUT, signOut)
}

function DeviceRow({ device }: { device: Device }) {
  const signOut = useApp((state) => state.signOutDevice)
  const [open, setOpen] = useState<"menu" | "details" | null>(null)
  const used = `${LAST_USED} ${lastUsed(device.last_seen, Date.now())}`
  const actions = [
    { testID: `device-details-${device.id}`, icon: icons.notice.info, title: DETAILS, onPress: () => setOpen("details") },
    ...(device.current || device.unsaved_sign_out ? [] : [{
      testID: `device-sign-out-${device.id}`, icon: icons.signOut, title: SIGN_OUT, onPress: () => confirmDeviceSignOut(device.label, () => void signOut(device.id)),
    }]),
  ]
  return (
    <MotionView {...ROW_MOTION} testID={`device-${device.id}`} className="border-b border-border py-1">
      <ListRow icon={icons.devices} title={device.label} meta={device.unsaved_sign_out ? NOT_SAVED : used}
        pills={device.current && <StatusPill testID="this-device" label={THIS_DEVICE} tone="ok" />}
        aside={device.unsaved_sign_out && <Button testID={`device-retry-${device.id}`} icon={icons.retry} label={RETRY} onPress={() => void signOut(device.id)} />}
        menu={{ testID: `device-more-${device.id}`, label: `${MORE_FOR} ${device.label}`, onPress: () => setOpen("menu") }} />
      {open === "menu" && <ActionMenu title={device.label} visible testID={`device-menu-${device.id}`} actions={actions} onClose={() => setOpen(null)} />}
      {open === "details" && <BottomSheet testID={`device-details-sheet-${device.id}`} visible onClose={() => setOpen(null)} header={<SheetTitle>{device.label}</SheetTitle>}>
        <DetailRow label={SIGNED_IN} value={formatTime(device.created_at)} />
        <DetailRow label={LAST_USED} value={lastUsed(device.last_seen, Date.now())} />
        <DetailRow label={EXPIRES} value={formatTime(device.expires_at)} />
        {device.push && <DetailRow label={PUSH} value={pushText(device.push)} />}
      </BottomSheet>}
    </MotionView>
  )
}

/** The devices signed in to the server shown, listed fresh each time it opens, each but this phone with Sign out. */
export function Devices() {
  const bottomInset = useBottomInset()
  const devices = useApp((state) => state.devices)
  const error = useApp((state) => state.devicesError)
  const refresh = useApp((state) => state.refreshDevices)
  const [refreshing, setRefreshing] = useState(false)
  const notSaved = devices?.find((device) => device.unsaved_sign_out !== null)?.unsaved_sign_out

  useEffect(() => {
    void refresh()
  }, [refresh])

  async function pull() {
    setRefreshing(true)
    try {
      await refresh()
    } finally {
      setRefreshing(false)
    }
  }

  return (
    <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-3 p-4" contentContainerStyle={bottomInset} refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void pull()} />}>
      <Text className="text-sm text-muted-foreground">{DEVICES_DETAIL}</Text>
      {notSaved && <Notice tone="danger" text={UNSAVED_SIGN_OUTS[notSaved]} />}
      {error && <Notice tone="danger" text={error} />}
      {devices === null && error === null && <ActivityIndicator testID="devices-loading" />}
      {devices?.length === 0 && <EmptyState testID="devices-none" icon={icons.devices} text={NO_DEVICES} />}
      <View>
        {devices?.map((device) => <DeviceRow key={device.id} device={device} />)}
      </View>
    </ScrollView>
  )
}
