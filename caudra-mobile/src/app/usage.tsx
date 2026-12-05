import { useEffect, useState } from "react"
import { RefreshControl, ScrollView, Text, View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"

import type { Credential } from "@/credentials/api"
import { credentialName, credentialStates, NO_CREDENTIALS, readingAge, resetText, sessionUsage, windowUsage } from "@/credentials/usage"
import { useCredentials } from "@/headless/use-credentials"
import { useApp } from "@/store"
import { ServerScreen } from "~/servers/server-screen"
import { DetailRow } from "~/ui/detail-row"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { useBottomInset } from "~/ui/bottom-inset"
import { QuotaBar } from "~/usage/quota-bar"
import { useVisible } from "~/usage/visible"
import { HeaderAction } from "~/workbench/header-action"

const TITLE = "Usage"
const REFRESH = "Refresh"
const SCOPE = "Provider quotas on this server. Linked nodes are not included."
const LOADING = "Loading credentials…"
const SESSION_USAGE = "Session usage"
const UNPRICED = "Some turns have no reported price."

function CredentialRow({ credential }: { credential: Credential }) {
  return <View className="gap-3 rounded-lg border border-border p-4">
    <View>
      <Text className="text-base font-semibold text-foreground">{credentialName(credential)}</Text>
      <Text className="text-sm text-muted-foreground">{[credentialStates[credential.state], credential.plan, credential.pinned && "Pinned"].filter(Boolean).join(" · ")}</Text>
    </View>
    {credential.windows.map(window => <View key={window.label} className="gap-1">
      <Text className="text-sm text-foreground">{windowUsage(window.label, window.used_percent)}</Text>
      <QuotaBar percent={window.used_percent} />
      <Text className="text-xs text-muted-foreground">{resetText(window.resets_at)}</Text>
    </View>)}
    <Text className="text-xs text-muted-foreground">{readingAge(credential.reading_age_secs)}</Text>
  </View>
}

function Usage({ session }: { session?: string }) {
  const bottomInset = useBottomInset()
  const { data, error, busy, refresh } = useCredentials(useVisible())
  const [pulled, setPulled] = useState(false)
  useEffect(() => { if (!busy) setPulled(false) }, [busy])
  const totals = useApp(state => state.sessions[session ?? state.activeSessionId ?? ""]?.totals)
  const facts = sessionUsage(totals)
  return <ScrollView
    className="flex-1 bg-background"
    contentContainerClassName="gap-4 p-4"
    contentContainerStyle={bottomInset}
    refreshControl={<RefreshControl refreshing={pulled && busy} onRefresh={() => { setPulled(true); refresh() }} />}
  >
    <Stack.Screen options={{
      title: TITLE,
      headerRight: ({ tintColor }) => <HeaderAction testID="usage-refresh" label={REFRESH} icon={icons.refresh} tint={tintColor} disabled={busy} onPress={refresh} />,
    }} />
    <Text className="text-sm text-muted-foreground">{SCOPE}</Text>
    {error && <Notice tone="danger" text={error} />}
    {!error && !data && <Notice text={LOADING} />}
    {data?.providers.length === 0 && <EmptyState icon={icons.usage} text={NO_CREDENTIALS} />}
    {data?.providers.map(provider => <View key={provider.provider} className="gap-2">
      <Text accessibilityRole="header" className="text-lg font-semibold text-foreground">{provider.name}{provider.auto ? " · Auto" : ""}</Text>
      {provider.credentials.map(credential => <CredentialRow key={credential.name} credential={credential} />)}
    </View>)}
    {facts.length > 0 && <View className="gap-2">
      <Text accessibilityRole="header" className="text-lg font-semibold text-foreground">{SESSION_USAGE}</Text>
      {facts.map(fact => <DetailRow key={fact.label} label={fact.label} value={fact.value} />)}
      {totals && totals.priced < totals.reports && <Text className="text-xs text-muted-foreground">{UNPRICED}</Text>}
    </View>}
  </ScrollView>
}

export default function UsageScreen() {
  const { session } = useLocalSearchParams<{ session?: string }>()
  return <ServerScreen>{() => <Usage session={session} />}</ServerScreen>
}
