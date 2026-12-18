import { useCallback, useState } from "react"
import { Text, View } from "react-native"
import { router, Stack, useFocusEffect } from "expo-router"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { notificationCheckHref } from "~/navigation/routes"
import { NotificationPolicySettings } from "~/push/policy-settings"
import { AddressList } from "~/servers/address-list"
import { useServers } from "~/servers/provider"
import type { ServerConnection } from "~/servers/connection"
import type { ServerRecord } from "~/servers/registry"
import { ON_THIS_PHONE, RENAME_SERVER, RenameServer } from "~/servers/rename-server"
import { RouteLabel } from "~/servers/route-label"
import { serverName } from "~/servers/server-name"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"
import { SUPPORTED, useServerPush } from "~/settings/push"
import { SettingsBlock, SettingsGroup, SettingsRow, SettingsScroll, SettingSwitch } from "~/settings/rows"
import { QUIET_HOURS_TITLE } from "~/settings/pages"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { push } from "../../modules/push"

const CONNECTION = "Connection"
const NOTIFICATIONS = "Notifications"
const RECEIVE = "Receive notifications"
const ON_THIS_PHONE_TITLE = "On this phone"
const NOT_PAIRED = "This phone is no longer paired with this server."
const TRY_AGAIN = "Try again"
const SEND_TEST = "Send test notification"
const CHECK_NOTIFICATIONS = "Check notifications"
const LAST_ACCEPTED = "Last accepted"
const QUIET_HOURS_SUMMARY = "Pause alerts for set hours, and pick which finished turns alert"
const SIGN_OUT_SUMMARY = "This phone forgets the server until you pair it again"

function NotificationsGroup({ server, connection, reached }: { server: ServerRecord; connection: ServerConnection | null; reached: boolean }) {
  const { manager, registration, state, allowed, notice, summary } = useServerPush(server.id)
  const [busy, setBusy] = useState(false)
  const [last, setLast] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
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

  return (
    <>
      <SettingsGroup title={NOTIFICATIONS}>
        <SettingSwitch testID={`push-enabled-${server.id}`} label={RECEIVE} value={state.enabled === true} disabled={!SUPPORTED || busy} onChange={(value) => void enable(value)} />
        <SettingsBlock>
          <SetupChecklist reached={reached} allowed={allowed} accepted={last !== null} />
          <Text testID={`push-notice-${server.id}`} accessibilityLiveRegion="polite"
            className={`text-sm ${summary?.tone === "warning" ? "text-amber-700 dark:text-amber-400" : "text-muted-foreground"}`}>{notice}</Text>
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
        </SettingsBlock>
        {SUPPORTED && connection && <SettingsRow testID={`settings-policy-${server.id}`} icon={icons.quietHours} title={QUIET_HOURS_TITLE} summary={QUIET_HOURS_SUMMARY} onPress={() => setPolicy(true)} />}
      </SettingsGroup>
      {policy && connection && <BottomSheet testID={`settings-policy-sheet-${server.id}`} visible onClose={() => setPolicy(false)} header={<SheetTitle>{QUIET_HOURS_TITLE}</SheetTitle>}>
        <NotificationPolicySettings store={connection.store} />
      </BottomSheet>}
    </>
  )
}

function ServerPage({ server }: { server: ServerRecord }) {
  const { signOut, active, rename, connectionFor } = useServers()
  const connection = connectionFor(server.id)
  const reached = useReached(connection)
  const name = serverName(server)
  const [renaming, setRenaming] = useState(false)
  return (
    <>
      <Stack.Screen options={{ title: name }} />
      <SettingsScroll>
        <NotificationsGroup server={server} connection={connection} reached={reached} />
        <SettingsGroup title={CONNECTION}>
          <SettingsBlock>
            {active?.id === server.id && <View className="flex-row"><RouteLabel connection={active} /></View>}
            <AddressList server={server} reached={reached} />
          </SettingsBlock>
        </SettingsGroup>
        <SettingsGroup title={ON_THIS_PHONE_TITLE}>
          <SettingsRow testID={`settings-rename-${server.id}`} icon={icons.rename} title={RENAME_SERVER} summary={ON_THIS_PHONE} chevron={false} onPress={() => setRenaming(true)} />
          <SettingsRow testID={`settings-sign-out-${server.id}`} icon={icons.signOut} title={SIGN_OUT} summary={SIGN_OUT_SUMMARY} chevron={false} danger
            onPress={() => confirmSignOut(name, async () => {
              await signOut(server.id)
              router.back()
            })} />
        </SettingsGroup>
      </SettingsScroll>
      {renaming && <RenameServer server={server} onRename={(label) => rename(server.id, label)} onClose={() => setRenaming(false)} />}
    </>
  )
}

/** One paired server: how the phone reaches it, its notifications, and how this phone names or forgets it. */
export function ServerSettings({ id }: { id: string }) {
  const { registry } = useServers()
  const server = useStore(registry.state, (state) => state.servers.find((listed) => listed.id === id))
  if (!server) return <EmptyState icon={icons.server} text={NOT_PAIRED} />
  return <ServerPage server={server} />
}
