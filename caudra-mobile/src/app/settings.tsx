import { useCallback, useMemo, useState } from "react"
import { Linking, Platform, Share, Text, View } from "react-native"
import Constants from "expo-constants"
import { router, Stack, useFocusEffect } from "expo-router"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { collectDiagnostics } from "~/diagnostics/collect"
import { diagnosticsReport } from "~/diagnostics/report"
import { ARCHIVED_ROUTE, DEVICES_ROUTE, notificationCheckHref, TERMINALS_ROUTE, USAGE_ROUTE } from "~/navigation/routes"
import { ChannelList } from "~/push/channel-list"
import { NotificationPolicySettings } from "~/push/policy-settings"
import { usePush } from "~/push/provider"
import type { PushStatus } from "~/push/registration"
import type { PromotionStatus } from "../../modules/push"
import { AddressList } from "~/servers/address-list"
import { MERGE, SAME_SERVER, sameServerGroups } from "~/servers/merge"
import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { RENAME_ACTION, RenameServer } from "~/servers/rename-server"
import { RouteLabel } from "~/servers/route-label"
import { serverName } from "~/servers/server-name"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { ActionMenu } from "~/ui/action-menu"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { chooseFullScreen, useFullScreenChoice } from "~/ui/full-screen"
import type { ScreenKind } from "~/ui/screen-choices"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { chooseKeepAwake, useKeepAwakeChoice } from "~/ui/keep-awake"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { SectionScroll } from "~/ui/section-scroll"
import { Switch } from "~/ui/switch"
import { applePush, push } from "../../modules/push"
import { terminalKeys } from "../../modules/terminal-keys"
import { chooseClipboardAccess, CLIPBOARD_CHOICES, clipboardAccess, type ClipboardChoice, type ClipboardUse } from "~/terminal/clipboard-access"
import { chooseTerminalPreference, useTerminalPreference, type TerminalPreferences } from "~/terminal/preferences"
import { ChoiceChips } from "~/ui/choice-chips"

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
const TERMINAL = "Terminal"
const CHATS = "Chats"
/** What Settings calls each kind of screen, in its switches' labels and test IDs. */
const SCREENS: Record<ScreenKind, string> = { terminal: "terminals", chat: "chats" }
const SWIPE_FOR_BARS = Platform.select({ android: " Swipe in from an edge of the screen to show the system bars for a moment.", default: "" })
const screenDetail = (where: string) =>
  `The full screen and keep screen on buttons in a ${where} change these too. The screen stays on only while the ${where} is open and the app is in the foreground.${SWIPE_FOR_BARS}`
const VOLUME_KEYS = "Volume keys as Ctrl and Fn"
const VOLUME_KEYS_DETAIL = "Volume down holds Ctrl and volume up holds Fn for the next key. With Fn, W, A, S and D are the arrows, P and N page up and down, T is Tab, E is Escape, and the digits are F1 to F10. A hardware keyboard's own volume keys still change the volume."
const BACK_ESCAPE = "Back sends Escape"
const BACK_ESCAPE_DETAIL = "Back sends Escape instead of leaving the terminal or full screen. The back arrow and Exit full screen still do."
const HAPTICS = "Haptic feedback"
const HAPTICS_DETAIL = "The phone vibrates briefly for each extra key and for the terminal's bell, if Android's touch feedback is on."
/** The terminal preferences this platform can keep. Only Android has the volume, Back and haptic hooks. */
const KEY_PREFERENCES: { key: keyof TerminalPreferences; testID: string; label: string; detail: string }[] = terminalKeys
  ? [
      { key: "volumeKeys", testID: "terminal-volume-keys", label: VOLUME_KEYS, detail: VOLUME_KEYS_DETAIL },
      { key: "backSendsEscape", testID: "terminal-back-escape", label: BACK_ESCAPE, detail: BACK_ESCAPE_DETAIL },
      { key: "haptics", testID: "terminal-haptics", label: HAPTICS, detail: HAPTICS_DETAIL },
    ]
  : []
const CLIPBOARD_USES: { use: ClipboardUse; label: string }[] = [
  { use: "write", label: "Programs may copy to the clipboard" },
  { use: "read", label: "Programs may read the clipboard" },
]
const CLIPBOARD_CHOICE_LABELS: Record<ClipboardChoice, string> = { ask: "Ask", always: "Always", never: "Never" }
const CLIPBOARD_OPTIONS = CLIPBOARD_CHOICES.map((value) => ({ value, label: CLIPBOARD_CHOICE_LABELS[value] }))
const clipboardDetail = (server: string) =>
  `These apply to terminals on ${server}. Programs such as tmux and Neovim use OSC 52 to copy and paste. A program that reads the clipboard sees whatever you copied last, passwords included.`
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
  const { signOut, connectionFor, active, rename } = useServers()
  const connection = connectionFor(server.id)
  const name = serverName(server)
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
  const [renaming, setRenaming] = useState(false)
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
    { testID: `settings-rename-${server.id}`, icon: icons.rename, title: RENAME_ACTION, onPress: () => setRenaming(true) },
    ...(SUPPORTED && connection ? [{ testID: `settings-policy-${server.id}`, icon: icons.quietHours, title: NOTIFICATION_POLICY, onPress: () => setPolicy(true) }] : []),
    { testID: `settings-sign-out-${server.id}`, icon: icons.signOut, title: SIGN_OUT, onPress: () => confirmSignOut(name, () => signOut(server.id)) },
  ]
  return (
    <View className="gap-3 rounded-lg border border-border py-3 pl-4 pr-1">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.server} className="text-foreground" />
        <Text className="min-w-0 flex-1 text-lg font-semibold text-foreground">{name}</Text>
        {active?.id === server.id && connection && <RouteLabel connection={connection} />}
        <IconButton testID={`settings-server-more-${server.id}`} icon={icons.more} label={`${MORE_FOR} ${name}`} onPress={() => setMenu(true)} />
      </View>
      <View className="gap-3 pr-3">
        <SetupChecklist reached={reached} allowed={allowed} accepted={last !== null} />
        <AddressList server={server} reached={reached} />
        <View className="flex-row items-center justify-between gap-4">
          <View className="min-w-0 flex-1">
            <Text className="text-foreground">{NOTIFICATIONS}</Text>
            <Text className="text-sm text-muted-foreground">{notice}</Text>
          </View>
          <Switch testID={`push-enabled-${server.id}`} accessibilityLabel={`${NOTIFICATIONS} for ${name}`} value={state.enabled === true} disabled={!SUPPORTED || busy} onValueChange={(value) => void enable(value)} />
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
      {menu && <ActionMenu title={name} visible testID={`settings-server-menu-${server.id}`} actions={actions} onClose={() => setMenu(false)} />}
      {renaming && <RenameServer server={server} onRename={(label) => rename(server.id, label)} onClose={() => setRenaming(false)} />}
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
    <Notice testID={`same-server-${first}`} text={`${SAME_SERVER}: ${group.map(serverName).join(", ")}`} action={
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

/** How a kind of screen opens and whether it keeps the display on. */
function ScreenSettings({ kind }: { kind: ScreenKind }) {
  const full = useFullScreenChoice(kind)
  const kept = useKeepAwakeChoice(kind)
  const screens = SCREENS[kind]
  return (
    <View className="gap-3">
      <ChoiceSwitch testID={`full-screen-${screens}`} label={`Open ${screens} in full screen`} value={full} onChange={(value) => chooseFullScreen(kind, value)} />
      <ChoiceSwitch testID={`keep-awake-${screens}`} label={`Keep the screen on in ${screens}`} value={kept} onChange={(value) => chooseKeepAwake(kind, value)} />
      <Text className="text-muted-foreground">{screenDetail(kind)}</Text>
    </View>
  )
}

function TerminalPreferenceSwitch({ preference, testID, label, detail }: { preference: keyof TerminalPreferences; testID: string; label: string; detail: string }) {
  const value = useTerminalPreference(preference)
  return (
    <View className="gap-3">
      <ChoiceSwitch testID={testID} label={label} value={value} onChange={(chosen) => chooseTerminalPreference(preference, chosen)} />
      <Text className="text-muted-foreground">{detail}</Text>
    </View>
  )
}

/** What the shown server's terminal programs may do with the clipboard, which the server's own storage keeps. */
function TerminalClipboardSettings({ server }: { server: ServerRecord }) {
  const { registry } = useServers()
  const storage = registry.storageFor(server.id)
  const [access, setAccess] = useState(() => clipboardAccess(storage))
  // A terminal's Always allow changes it while Settings waits in the stack.
  useFocusEffect(useCallback(() => setAccess(clipboardAccess(storage)), [storage]))
  return (
    <View className="gap-3">
      {CLIPBOARD_USES.map(({ use, label }) => (
        <View key={use} className="gap-2">
          <Text className="text-foreground">{label}</Text>
          <ChoiceChips testID={`terminal-clipboard-${use}`} label={label} options={CLIPBOARD_OPTIONS} chosen={access[use]} onChoose={(choice) => {
            chooseClipboardAccess(storage, use, choice)
            setAccess(clipboardAccess(storage))
          }} />
        </View>
      ))}
      <Text className="text-muted-foreground">{clipboardDetail(server.name)}</Text>
    </View>
  )
}

function TerminalSettings({ server }: { server: ServerRecord | undefined }) {
  return (
    <View className="gap-3">
      <ScreenSettings kind="terminal" />
      {KEY_PREFERENCES.map(({ key, ...preference }) => <TerminalPreferenceSwitch key={key} preference={key} {...preference} />)}
      {server && <TerminalClipboardSettings key={server.id} server={server} />}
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
        { key: "terminal", title: TERMINAL, icon: icons.terminal, body: <TerminalSettings server={servers.find((server) => server.id === activeId)} /> },
        { key: "chats", title: CHATS, icon: icons.chats, body: <ScreenSettings kind="chat" /> },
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
