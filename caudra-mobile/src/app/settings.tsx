import { useEffect, useState } from "react"
import { Linking, Platform, Pressable, ScrollView, Share, Switch, Text, View } from "react-native"
import Constants from "expo-constants"
import { router, Stack } from "expo-router"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { collectDiagnostics } from "~/diagnostics/collect"
import { diagnosticsReport } from "~/diagnostics/report"
import { ARCHIVED_ROUTE, DEVICES_ROUTE } from "~/navigation/routes"
import { NotificationPolicySettings } from "~/push/policy-settings"
import { usePush } from "~/push/provider"
import type { PushStatus } from "~/push/registration"
import type { PromotionStatus } from "../../modules/push"
import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { chooseFullScreen, useFullScreenChoice } from "~/ui/full-screen"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { applePush, push } from "../../modules/push"

const TITLE = "Settings"
const APP_NAME = "Caudra"
const NOTIFICATIONS = "Notifications"
const PAIRED_SERVERS = "Paired servers"
const NO_SERVERS = "No paired servers"
const TRY_AGAIN = "Try again"
const CHANGE_SERVICE = "Change push service"
const NO_SERVICE = "No push service selected"
const BUILT_IN_SERVICE = " (built-in FCM)"
const OPEN_SETTINGS = Platform.select({ ios: "Open iOS Settings", default: "Open Android notification settings" })
const SEND_TEST = "Send test notification"
const DELIVERY_DETAIL = "Once the push service accepts the test, your phone should show the alert shortly."
const NOT_SUPPORTED = "Push is not available on this platform yet."
const LIVE_PROGRESS = "Live progress"
const FOLLOW_TURNS = "Show progress of messages sent from this phone"
const FOLLOW_TURNS_DETAIL = "An ongoing notification shows the session's todos until its turn ends. Follow in a chat shows it for any session."
const COUNTS_ONLY = "Counts only"
const COUNTS_ONLY_DETAIL = "The card says how many todos are done, not what they are."
const OPEN_PROMOTION = "Open live update settings"
const PROMOTION: Record<PromotionStatus, string> = {
  allowed: "Android may show the card as a chip in the status bar.",
  blocked: "Android keeps the card out of the status bar. Allow live updates for Caudra to show it there.",
  unsupported: "This Android version shows the card as an ordinary notification.",
}
const STATUS: Record<PushStatus, string> = {
  off: "Notifications off",
  starting: "Registering with the push service…",
  on: "Notifications on",
  "server-off": "This server has push off. Set push = true under [experimental] in its global caudra.toml, then restart caudra serve.",
  unavailable: "Push could not start on this server. Check its output, then restart caudra serve.",
  permission: Platform.select({
    ios: "Notifications are blocked. Allow them in iOS Settings, then try again.",
    default: "Notifications are blocked or no push service was selected. Check Android settings, then try again.",
  }),
  error: "Push registration failed",
}
/** Whether this platform has a push module: UnifiedPush on Android, APNs on iOS. */
const SUPPORTED = !!(push ?? applePush)
const LAST_ACCEPTED = "Last accepted:"
const DELIVERY_WINDOW = "Test history starts over when the server restarts."
const EXPORT_DIAGNOSTICS = "Export diagnostics"
const EXPORT_DETAIL = "Builds a report of versions, connection, and push state for you to share. It leaves out prompts, titles, server names, addresses, paths, and tokens. The app uploads nothing itself."
const DIAGNOSTICS_TITLE = "Caudra diagnostics"
const DEVICES = "Devices"
const FULL_SCREEN_TERMINALS = "Open terminals in full screen"
const FULL_SCREEN_CHATS = "Open chats in full screen"
const FULL_SCREEN_SETS = "Full screen and Exit full screen in a terminal or chat change these too."
const FULL_SCREEN_DETAIL = Platform.select({
  android: `${FULL_SCREEN_SETS} Swipe in from an edge of the screen to show the system bars for a moment.`,
  default: FULL_SCREEN_SETS,
})
const ARCHIVED_SESSIONS = "Archived sessions"

function serviceText(name: string, embedded: boolean): string {
  return `Push service: ${name}${embedded ? BUILT_IN_SERVICE : ""}`
}

function ServerSettings({ server }: { server: ServerRecord }) {
  const { signOut, connectionFor, active } = useServers()
  const connection = connectionFor(server.id)
  const reached = useReached(connection)
  const manager = usePush()
  const allowed = useStore(manager.device, (device) => device.allowed)
  const registration = manager.registration(server.id)
  const state = useStore(registration.state)
  const [busy, setBusy] = useState(false)
  const [last, setLast] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!SUPPORTED || busy || !reached) return
    let current = true
    void registration.lastAccepted().then((date) => { if (current) setLast(date) }, () => {})
    return () => { current = false }
  }, [registration, busy, reached])

  async function sendTest() {
    setBusy(true)
    setError(null)
    try {
      setLast(await registration.testDelivery())
    } catch (failure) {
      setError(errorMessage(failure))
    } finally {
      setBusy(false)
    }
  }

  async function enable(value: boolean) {
    setBusy(true)
    try {
      await manager.enable(server.id, value)
    } finally {
      setBusy(false)
    }
  }

  return (
    <View className="gap-3 rounded-lg border border-border p-4">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.server} className="text-foreground" />
        <Text className="text-lg font-semibold text-foreground">{server.name}</Text>
      </View>
      <SetupChecklist reached={reached} allowed={allowed} accepted={last !== null} />
      <Text className="text-muted-foreground">{last ? `${LAST_ACCEPTED} ${new Date(last).toLocaleString()}. ${DELIVERY_WINDOW}` : DELIVERY_WINDOW}</Text>
      <View className="flex-row items-center justify-between gap-4">
        <Text className="text-foreground">{NOTIFICATIONS}</Text>
        <Switch testID={`push-enabled-${server.id}`} accessibilityLabel={`${NOTIFICATIONS} for ${server.name}`} value={state.enabled === true} disabled={!SUPPORTED || busy} onValueChange={(value) => void enable(value)} />
      </View>
      <Text className="text-muted-foreground">{!SUPPORTED ? NOT_SUPPORTED : !allowed && state.enabled ? STATUS.permission : state.detail ?? STATUS[state.status]}</Text>
      {SUPPORTED && state.enabled && state.status !== "on" && (
        <Pressable testID={`push-retry-${server.id}`} accessibilityRole="button" disabled={busy} onPress={() => void enable(true)} className="flex-row items-center gap-1.5">
          <Icon icon={icons.refresh} size="sm" className="text-primary" />
          <Text className="text-primary">{TRY_AGAIN}</Text>
        </Pressable>
      )}
      {SUPPORTED && <>
        <Pressable accessibilityRole="button" testID={`push-test-${server.id}`} disabled={!allowed || busy || !state.enabled} onPress={() => void sendTest()} className="flex-row items-center justify-center gap-1.5 rounded-md bg-primary p-3 disabled:opacity-50">
          <Icon icon={icons.sendTest} size="sm" className="text-primary-foreground" />
          <Text className="text-center text-primary-foreground">{SEND_TEST}</Text>
        </Pressable>
        <Text className="text-muted-foreground">{DELIVERY_DETAIL}</Text>
        {error && <Text className="text-destructive">{error}</Text>}
      </>}
      {SUPPORTED && connection && <NotificationPolicySettings store={connection.store} />}
      {active?.id === server.id && <Pressable testID={`settings-devices-${server.id}`} accessibilityRole="button" className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-4" onPress={() => router.push(DEVICES_ROUTE)}>
        <Icon icon={icons.devices} size="sm" className="text-foreground" />
        <Text className="text-foreground">{DEVICES}</Text>
      </Pressable>}
      <Pressable testID={`settings-sign-out-${server.id}`} onPress={() => confirmSignOut(server.name, () => signOut(server.id))}>
        <Text className="text-destructive">{SIGN_OUT}</Text>
      </Pressable>
    </View>
  )
}

function LiveProgressSettings() {
  const manager = usePush()
  const settings = useStore(manager.liveSettings)
  const promotion = useStore(manager.device, (device) => device.promotion)
  return (
    <View className="gap-3">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.follow} className="text-foreground" />
        <Text className="text-lg font-semibold text-foreground">{LIVE_PROGRESS}</Text>
      </View>
      <View className="flex-row items-center justify-between gap-4">
        <Text className="flex-1 text-foreground">{FOLLOW_TURNS}</Text>
        <Switch testID="live-follow-turns" accessibilityLabel={FOLLOW_TURNS} value={settings.followTurns} onValueChange={(followTurns) => manager.setLiveSettings({ ...settings, followTurns })} />
      </View>
      <Text className="text-muted-foreground">{FOLLOW_TURNS_DETAIL}</Text>
      <View className="flex-row items-center justify-between gap-4">
        <Text className="flex-1 text-foreground">{COUNTS_ONLY}</Text>
        <Switch testID="live-counts-only" accessibilityLabel={COUNTS_ONLY} value={settings.countsOnly} onValueChange={(countsOnly) => manager.setLiveSettings({ ...settings, countsOnly })} />
      </View>
      <Text className="text-muted-foreground">{COUNTS_ONLY_DETAIL}</Text>
      <Text testID="live-promotion" className="text-muted-foreground">{PROMOTION[promotion]}</Text>
      {promotion === "blocked" && <Pressable testID="live-promotion-settings" onPress={() => push?.openPromotionSettings()}>
        <Text className="text-primary">{OPEN_PROMOTION}</Text>
      </Pressable>}
    </View>
  )
}

function FullScreenSettings() {
  const terminal = useFullScreenChoice("terminal")
  const chat = useFullScreenChoice("chat")
  return (
    <View className="gap-3">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.fullScreen} size="lg" className="text-foreground" />
        <Text className="text-xl font-semibold text-foreground">{FULL_SCREEN}</Text>
      </View>
      <View className="flex-row items-center justify-between gap-4">
        <Text className="flex-1 text-foreground">{FULL_SCREEN_TERMINALS}</Text>
        <Switch testID="full-screen-terminals" accessibilityLabel={FULL_SCREEN_TERMINALS} value={terminal} onValueChange={(full) => chooseFullScreen("terminal", full)} />
      </View>
      <View className="flex-row items-center justify-between gap-4">
        <Text className="flex-1 text-foreground">{FULL_SCREEN_CHATS}</Text>
        <Switch testID="full-screen-chats" accessibilityLabel={FULL_SCREEN_CHATS} value={chat} onValueChange={(full) => chooseFullScreen("chat", full)} />
      </View>
      <Text className="text-muted-foreground">{FULL_SCREEN_DETAIL}</Text>
    </View>
  )
}

function ExportDiagnostics() {
  const { registry, connectionFor } = useServers()
  const manager = usePush()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function share() {
    setBusy(true)
    setError(null)
    try {
      const report = diagnosticsReport(await collectDiagnostics(registry, connectionFor, manager))
      await Share.share({ title: DIAGNOSTICS_TITLE, message: report })
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  return (
    <View className="gap-2">
      <Pressable testID="export-diagnostics" accessibilityRole="button" disabled={busy} onPress={() => void share()} className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-4 disabled:opacity-50">
        <Icon icon={icons.diagnostics} size="sm" className="text-foreground" />
        <Text className="text-foreground">{EXPORT_DIAGNOSTICS}</Text>
      </Pressable>
      <Text className="text-muted-foreground">{EXPORT_DETAIL}</Text>
      {error && <Text className="text-destructive">{error}</Text>}
    </View>
  )
}

export default function SettingsScreen() {
  const { registry } = useServers()
  const manager = usePush()
  const { allowed, service } = useStore(manager.device)
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function changeService() {
    setBusy(true)
    setError(null)
    try {
      await manager.changeService()
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  return (
    <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-6 p-4 pb-12">
      <Stack.Screen options={{ title: TITLE }} />
      {activeId && <Pressable accessibilityRole="button" className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-4" onPress={() => router.push("/usage")}>
        <Icon icon={icons.usage} size="sm" className="text-foreground" />
        <Text className="text-foreground">Usage</Text>
      </Pressable>}
      {activeId && <Pressable testID="settings-archived" accessibilityRole="button" className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-4" onPress={() => router.push(ARCHIVED_ROUTE)}>
        <Icon icon={icons.archive} size="sm" className="text-foreground" />
        <Text className="text-foreground">{ARCHIVED_SESSIONS}</Text>
      </Pressable>}
      {activeId && <Pressable accessibilityRole="button" className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-4" onPress={() => router.push("/terminals")}>
        <Icon icon={icons.terminal} size="sm" className="text-foreground" />
        <Text className="text-foreground">Terminals</Text>
      </Pressable>}
      <View className="gap-3">
        <View className="flex-row items-center gap-2">
          <Icon icon={icons.notifications} size="lg" className="text-foreground" />
          <Text className="text-xl font-semibold text-foreground">{NOTIFICATIONS}</Text>
        </View>
        {!SUPPORTED && <Text className="text-muted-foreground">{NOT_SUPPORTED}</Text>}
        {push && <>
          <Text className="text-muted-foreground">{service ? serviceText(service.name, service.embedded) : NO_SERVICE}</Text>
          <Pressable testID="push-change-service" disabled={busy} onPress={() => void changeService()} className="rounded-md border border-border p-3">
            <Text className="text-center text-foreground">{CHANGE_SERVICE}</Text>
          </Pressable>
        </>}
        {SUPPORTED && <>
          {!allowed && <Pressable testID="push-open-settings" accessibilityRole="button" onPress={() => void Linking.openSettings()} className="flex-row items-center gap-1.5">
            <Icon icon={icons.external} size="sm" className="text-primary" />
            <Text className="text-primary">{OPEN_SETTINGS}</Text>
          </Pressable>}
          {error && <Text className="text-destructive">{error}</Text>}
        </>}
        {push && <LiveProgressSettings />}
      </View>
      <FullScreenSettings />
      <View className="gap-3">
        <View className="flex-row items-center gap-2">
          <Icon icon={icons.server} size="lg" className="text-foreground" />
          <Text className="text-xl font-semibold text-foreground">{PAIRED_SERVERS}</Text>
        </View>
        {servers.map((server) => <ServerSettings key={server.id} server={server} />)}
        {servers.length === 0 && <Text className="text-muted-foreground">{NO_SERVERS}</Text>}
      </View>
      <ExportDiagnostics />
      <Text className="text-muted-foreground">{APP_NAME} {Constants.expoConfig?.version ?? ""}</Text>
    </ScrollView>
  )
}
