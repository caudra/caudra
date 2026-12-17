import { useState } from "react"
import { Linking, Platform, Text } from "react-native"
import { router, Stack } from "expo-router"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { ChannelList } from "~/push/channel-list"
import { usePush } from "~/push/provider"
import type { PromotionStatus } from "../../modules/push"
import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { serverName } from "~/servers/server-name"
import { NOTIFICATIONS_TITLE, serverSettingsHref } from "~/settings/pages"
import { NOT_SUPPORTED, SUPPORTED, useServerPush } from "~/settings/push"
import { SettingsBlock, SettingsGroup, SettingsRow, SettingsScroll, SettingSwitch } from "~/settings/rows"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { push } from "../../modules/push"

const BLOCKED = "This phone blocks notifications from Caudra."
const OPEN_SETTINGS = Platform.select({ ios: "Open iOS Settings", default: "Open Android notification settings" })
const PUSH_SERVICE = "Push service"
const PUSH_SERVICE_DETAIL = "The app that delivers notifications from every paired server to this phone."
const SERVERS = "Servers"
const SERVERS_DETAIL = "Each server sends its own notifications. Open one to turn them on or off, check them, or set quiet hours."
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

function ServerPushRow({ server }: { server: ServerRecord }) {
  const { notice, summary } = useServerPush(server.id)
  return <SettingsRow testID={`settings-notifications-server-${server.id}`} icon={icons.server} title={serverName(server)} summary={notice} tone={summary?.tone}
    onPress={() => router.push(serverSettingsHref(server.id))} />
}

function LiveProgressGroup() {
  const manager = usePush()
  const settings = useStore(manager.liveSettings)
  const promotion = useStore(manager.device, (device) => device.promotion)
  return (
    <SettingsGroup title={LIVE_PROGRESS}>
      <SettingSwitch testID="live-follow-turns" label={FOLLOW_TURNS} detail={FOLLOW_TURNS_DETAIL} value={settings.followTurns}
        onChange={(followTurns) => manager.setLiveSettings({ ...settings, followTurns })} />
      <SettingSwitch testID="live-counts-only" label={COUNTS_ONLY} detail={COUNTS_ONLY_DETAIL} value={settings.countsOnly}
        onChange={(countsOnly) => manager.setLiveSettings({ ...settings, countsOnly })} />
      <SettingsBlock>
        <Text testID="live-promotion" className="text-sm text-muted-foreground">{PROMOTION[promotion]}</Text>
        {promotion === "blocked" && <Button testID="live-promotion-settings" tone="ghost" icon={icons.external} label={OPEN_PROMOTION} onPress={() => push?.openPromotionSettings()} />}
      </SettingsBlock>
    </SettingsGroup>
  )
}

/** What this phone does with every server's notifications: whether they may show, through which service, and the live progress card. */
export function NotificationSettings() {
  const { registry } = useServers()
  const manager = usePush()
  const { allowed, channels } = useStore(manager.device)
  const servers = useStore(registry.state, (state) => state.servers)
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
      <Stack.Screen options={{ title: NOTIFICATIONS_TITLE }} />
      <SettingsScroll>
        {!SUPPORTED && <Notice text={NOT_SUPPORTED} />}
        {SUPPORTED && !allowed && <Notice tone="warning" text={BLOCKED} action={
          <Button testID="push-open-settings" icon={icons.external} label={OPEN_SETTINGS} onPress={() => void Linking.openSettings()} />
        } />}
        {push && <SettingsGroup title={PUSH_SERVICE} footer={PUSH_SERVICE_DETAIL}>
          <ChannelList channels={channels} disabled={busy} onChoose={(id) => void changeChannel(id)} />
          {error && <SettingsBlock><Notice tone="danger" text={error} /></SettingsBlock>}
        </SettingsGroup>}
        {SUPPORTED && servers.length > 0 && <SettingsGroup title={SERVERS} footer={SERVERS_DETAIL}>
          {servers.map((server) => <ServerPushRow key={server.id} server={server} />)}
        </SettingsGroup>}
        {push && <LiveProgressGroup />}
      </SettingsScroll>
    </>
  )
}
