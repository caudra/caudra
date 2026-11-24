import { useCallback, useMemo, useState } from "react"
import { Linking, Platform, Share, Text, View } from "react-native"
import Constants from "expo-constants"
import { router, Stack, useFocusEffect } from "expo-router"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { collectDiagnostics } from "~/diagnostics/collect"
import { diagnosticsReport } from "~/diagnostics/report"
import { ARCHIVED_ROUTE, DEVICES_ROUTE, notificationCheckHref, TERMINALS_ROUTE, USAGE_ROUTE } from "~/navigation/routes"
import { ChannelList } from "~/push/channel-list"
import { NotificationPolicySettings } from "~/push/policy-settings"
import { usePush } from "~/push/provider"
import type { PushStatus } from "~/push/registration"
import type { PromotionStatus } from "../../modules/push"
import { MERGE, SAME_SERVER, sameServerGroups } from "~/servers/merge"
import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { RouteLabel } from "~/servers/route-label"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { ActionMenu } from "~/ui/action-menu"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { chooseFullScreen, useFullScreenChoice } from "~/ui/full-screen"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { chooseKeepAwake, KEEP_SCREEN_ON, useKeepAwakeChoice } from "~/ui/keep-awake"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { SectionScroll } from "~/ui/section-scroll"
import { Switch } from "~/ui/switch"
import { applePush, push } from "../../modules/push"

const TITLE = "Settings"
const APP_NAME = "Caudra"
const NOTIFICATIONS = "Notifications"
const PAIRED_SERVERS = "Paired servers"
const NO_SERVERS = "No paired servers"
const TRY_AGAIN = "Try again"
const PUSH_SERVICE = "Push service"
const OPEN_SETTINGS = Platform.select({ ios: "Open iOS Settings", default: "Open Android notification settings" })
const SEND_TEST = "Send test notification"
const CHECK_NOTIFICATIONS = "Check notifications"
const NOT_SUPPORTED = "Push is not available on this platform yet."
const LIVE_PROGRESS = "Live progress"
const FOLLOW_TURNS = "Show progress of messages sent from this phone"
const FOLLOW_TURNS_DETAIL = "An ongoing notification shows the todos until the turn ends. Follow in a chat shows it for any session."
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
const LAST_ACCEPTED = "Last accepted"
const EXPORT_DIAGNOSTICS = "Export diagnostics"
const EXPORT_DETAIL = "A report of versions, connection and push state to share. It leaves out prompts, titles, server names, addresses, paths and tokens, and the app uploads nothing itself."
const DIAGNOSTICS_TITLE = "Caudra diagnostics"
const DEVICES = "Devices"
const USAGE = "Usage"
const TERMINALS = "Terminals"
const NOTIFICATION_POLICY = "Quiet hours and finished turns"
const MORE_FOR = "More for"
const FULL_SCREEN_TERMINALS = "Open terminals in full screen"
const FULL_SCREEN_CHATS = "Open chats in full screen"
const FULL_SCREEN_SETS = "Full screen and Exit full screen in a terminal or chat change these too."
const FULL_SCREEN_DETAIL = Platform.select({
  android: `${FULL_SCREEN_SETS} Swipe in from an edge of the screen to show the system bars for a moment.`,
  default: FULL_SCREEN_SETS,
})
const KEEP_AWAKE_TERMINALS = "Keep the screen on in terminals"
const KEEP_AWAKE_CHATS = "Keep the screen on in chats"
const KEEP_AWAKE_DETAIL = "The screen stays on only while the terminal or chat is open and the app is in the foreground. Keep screen on and Let screen turn off in a terminal or chat change these too."
const ARCHIVED_SESSIONS = "Archived sessions"

const DEVICES_ID = "settings-devices"
/** The active server's other screens, which Settings opens. */
const PLACES = [
  { testID: "settings-usage", title: USAGE, icon: icons.usage, route: USAGE_ROUTE },
  { testID: "settings-terminals", title: TERMINALS, icon: icons.terminal, route: TERMINALS_ROUTE },
  { testID: "settings-archived", title: ARCHIVED_SESSIONS, icon: icons.archive, route: ARCHIVED_ROUTE },
  { testID: DEVICES_ID, title: DEVICES, icon: icons.devices, route: DEVICES_ROUTE },
] as const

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
  const [menu, setMenu] = useState(false)
  const [policy, setPolicy] = useState(false)
  useFocusEffect(useCallback(() => {
    if (!SUPPORTED || busy || !reached) return
    let current = true
    void registration.lastAccepted().then((date) => { if (current) setLast(date) }, () => {})
    return () => { current = false }
  }, [registration, busy, reached]))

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

  const notice = !SUPPORTED ? NOT_SUPPORTED : !allowed && state.enabled ? STATUS.permission : state.detail ?? STATUS[state.status]
  const actions = [
    ...(SUPPORTED && connection ? [{ testID: `settings-policy-${server.id}`, icon: icons.quietHours, title: NOTIFICATION_POLICY, onPress: () => setPolicy(true) }] : []),
    { testID: `settings-sign-out-${server.id}`, icon: icons.signOut, title: SIGN_OUT, onPress: () => confirmSignOut(server.name, () => signOut(server.id)) },
  ]
  return (
    <View className="gap-3 rounded-lg border border-border py-3 pl-4 pr-1">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.server} className="text-foreground" />
        <Text className="min-w-0 flex-1 text-lg font-semibold text-foreground">{server.name}</Text>
        {active?.id === server.id && connection && <RouteLabel connection={connection} />}
        <IconButton testID={`settings-server-more-${server.id}`} icon={icons.more} label={`${MORE_FOR} ${server.name}`} onPress={() => setMenu(true)} />
      </View>
      <View className="gap-3 pr-3">
        <SetupChecklist reached={reached} allowed={allowed} accepted={last !== null} />
        <View className="flex-row items-center justify-between gap-4">
          <View className="min-w-0 flex-1">
            <Text className="text-foreground">{NOTIFICATIONS}</Text>
            <Text className="text-sm text-muted-foreground">{notice}</Text>
          </View>
          <Switch testID={`push-enabled-${server.id}`} accessibilityLabel={`${NOTIFICATIONS} for ${server.name}`} value={state.enabled === true} disabled={!SUPPORTED || busy} onValueChange={(value) => void enable(value)} />
        </View>
        {SUPPORTED && state.enabled && state.status !== "on" && (
          <View className="flex-row"><Button testID={`push-retry-${server.id}`} icon={icons.refresh} label={TRY_AGAIN} disabled={busy} onPress={() => void enable(true)} /></View>
        )}
        {SUPPORTED && <View className="flex-row flex-wrap items-center gap-3">
          {push
            ? <Button testID={`push-check-${server.id}`} icon={icons.notifications} label={CHECK_NOTIFICATIONS} disabled={!state.enabled} onPress={() => router.push(notificationCheckHref(server.id))} />
            : <Button testID={`push-test-${server.id}`} icon={icons.sendTest} label={SEND_TEST} busy={busy} disabled={!allowed || !state.enabled} onPress={() => void sendTest()} />}
          {last && <Text className="min-w-0 flex-1 text-sm text-muted-foreground">{`${LAST_ACCEPTED} ${new Date(last).toLocaleString()}`}</Text>}
        </View>}
        {error && <Notice tone="danger" text={error} />}
      </View>
      {menu && <ActionMenu title={server.name} visible testID={`settings-server-menu-${server.id}`} actions={actions} onClose={() => setMenu(false)} />}
      {policy && connection && <BottomSheet testID={`settings-policy-sheet-${server.id}`} visible onClose={() => setPolicy(false)} header={<SheetTitle>{NOTIFICATION_POLICY}</SheetTitle>}>
        <NotificationPolicySettings store={connection.store} />
      </BottomSheet>}
    </View>
  )
}

/** Entries that reach one server, and the action that keeps one of them. */
function SameServerNotice({ group }: { group: readonly ServerRecord[] }) {
  const { merge } = useServers()
  const [busy, setBusy] = useState(false)
  const first = group[0]!.id

  async function press() {
    setBusy(true)
    try {
      await merge(group.map(({ id }) => id))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Notice testID={`same-server-${first}`} text={`${SAME_SERVER}: ${group.map(({ name }) => name).join(", ")}`} action={
      <Button testID={`same-server-merge-${first}`} label={MERGE} busy={busy} onPress={() => void press()} />
    } />
  )
}

function LiveProgressSettings() {
  const manager = usePush()
  const settings = useStore(manager.liveSettings)
  const promotion = useStore(manager.device, (device) => device.promotion)
  return (
    <View className="gap-3">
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
      {promotion === "blocked" && <View className="flex-row">
        <Button testID="live-promotion-settings" tone="ghost" icon={icons.external} label={OPEN_PROMOTION} onPress={() => push?.openPromotionSettings()} />
      </View>}
    </View>
  )
}

function ChoiceSwitch({ testID, label, value, onChange }: { testID: string; label: string; value: boolean; onChange: (value: boolean) => void }) {
  return (
    <View className="flex-row items-center justify-between gap-4">
      <Text className="flex-1 text-foreground">{label}</Text>
      <Switch testID={testID} accessibilityLabel={label} value={value} onValueChange={onChange} />
    </View>
  )
}

function FullScreenSettings() {
  const terminal = useFullScreenChoice("terminal")
  const chat = useFullScreenChoice("chat")
  return (
    <View className="gap-3">
      <ChoiceSwitch testID="full-screen-terminals" label={FULL_SCREEN_TERMINALS} value={terminal} onChange={(full) => chooseFullScreen("terminal", full)} />
      <ChoiceSwitch testID="full-screen-chats" label={FULL_SCREEN_CHATS} value={chat} onChange={(full) => chooseFullScreen("chat", full)} />
      <Text className="text-muted-foreground">{FULL_SCREEN_DETAIL}</Text>
    </View>
  )
}

function KeepAwakeSettings() {
  const terminal = useKeepAwakeChoice("terminal")
  const chat = useKeepAwakeChoice("chat")
  return (
    <View className="gap-3">
      <ChoiceSwitch testID="keep-awake-terminals" label={KEEP_AWAKE_TERMINALS} value={terminal} onChange={(kept) => chooseKeepAwake("terminal", kept)} />
      <ChoiceSwitch testID="keep-awake-chats" label={KEEP_AWAKE_CHATS} value={chat} onChange={(kept) => chooseKeepAwake("chat", kept)} />
      <Text className="text-muted-foreground">{KEEP_AWAKE_DETAIL}</Text>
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
      <View className="flex-row">
        <Button testID="export-diagnostics" icon={icons.diagnostics} label={EXPORT_DIAGNOSTICS} busy={busy} onPress={() => void share()} />
      </View>
      <Text className="text-sm text-muted-foreground">{EXPORT_DETAIL}</Text>
      {error && <Notice tone="danger" text={error} />}
    </View>
  )
}

export default function SettingsScreen() {
  const { registry } = useServers()
  const manager = usePush()
  const { allowed, channels } = useStore(manager.device)
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const sameServers = useMemo(() => sameServerGroups(servers, registry.storageFor), [servers, registry])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function changeChannel(id: string) {
    setBusy(true)
    setError(null)
    try {
      await manager.changeChannel(id)
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <Stack.Screen options={{ title: TITLE }} />
      <SectionScroll sections={[
        { key: "notifications", title: NOTIFICATIONS, icon: icons.notifications, body: <>
          {!SUPPORTED && <Text className="text-muted-foreground">{NOT_SUPPORTED}</Text>}
          {push && <>
            <Text className="text-foreground">{PUSH_SERVICE}</Text>
            <ChannelList channels={channels} disabled={busy} onChoose={(id) => void changeChannel(id)} />
          </>}
          {SUPPORTED && <>
            {!allowed && <View className="flex-row">
              <Button testID="push-open-settings" icon={icons.external} label={OPEN_SETTINGS} onPress={() => void Linking.openSettings()} />
            </View>}
            {error && <Notice tone="danger" text={error} />}
          </>}
        </> },
        ...(push ? [{ key: "live-progress", title: LIVE_PROGRESS, icon: icons.follow, body: <LiveProgressSettings /> }] : []),
        { key: "full-screen", title: FULL_SCREEN, icon: icons.fullScreen, body: <FullScreenSettings /> },
        { key: "keep-awake", title: KEEP_SCREEN_ON, icon: icons.keepScreenOn, body: <KeepAwakeSettings /> },
        { key: "paired-servers", title: PAIRED_SERVERS, icon: icons.server, body: <>
          {sameServers.map((group) => <SameServerNotice key={group[0]!.id} group={group} />)}
          {servers.map((server) => <ServerSettings key={server.id} server={server} />)}
          {servers.length === 0 && <EmptyState icon={icons.server} text={NO_SERVERS} />}
        </> },
      ]} after={<View className="gap-3">
        <ExportDiagnostics />
        <Text className="text-muted-foreground">{APP_NAME} {Constants.expoConfig?.version ?? ""}</Text>
      </View>}>
        {activeId && <View>
          {PLACES.map(({ testID, title, icon, route }) => (
            <ListRow key={route} testID={testID === DEVICES_ID ? `${DEVICES_ID}-${activeId}` : testID} icon={icon} title={title} chevron onPress={() => router.push(route)} />
          ))}
        </View>}
      </SectionScroll>
    </>
  )
}
