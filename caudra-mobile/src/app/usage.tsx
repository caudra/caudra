import { Pressable, ScrollView, Text, View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"

import type { Account } from "@/accounts/api"
import { accountStates, NO_ACCOUNTS, readingAge, resetText, sessionUsage, windowUsage } from "@/accounts/usage"
import { useAccounts } from "@/headless/use-accounts"
import { useApp } from "@/store"
import { ServerScreen } from "~/servers/server-screen"
import { QuotaBar } from "~/usage/quota-bar"
import { useVisible } from "~/usage/visible"

function AccountRow({ account }: { account: Account }) {
  return <View className="gap-3 rounded-lg border border-border p-4">
    <View>
      <Text className="text-base font-semibold text-foreground">{account.name}</Text>
      <Text className="text-sm text-muted-foreground">{[accountStates[account.state], account.plan, account.pinned && "Pinned"].filter(Boolean).join(" · ")}</Text>
    </View>
    {account.windows.map(window => <View key={window.label} className="gap-1">
      <Text className="text-sm text-foreground">{windowUsage(window.label, window.used_percent)}</Text>
      <QuotaBar percent={window.used_percent} />
      <Text className="text-xs text-muted-foreground">{resetText(window.resets_at)}</Text>
    </View>)}
    <Text className="text-xs text-muted-foreground">{readingAge(account.reading_age_secs)}</Text>
  </View>
}

function Usage({ session }: { session?: string }) {
  const { data, error, busy, refresh } = useAccounts(useVisible())
  const totals = useApp(state => state.sessions[session ?? state.activeSessionId ?? ""]?.totals)
  const facts = sessionUsage(totals)
  return <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-4 p-4 pb-12">
    <Stack.Screen options={{ title: "Usage" }} />
    <Text className="text-sm text-muted-foreground">Provider quotas on this server. Linked nodes are not included.</Text>
    <Pressable accessibilityRole="button" className="min-h-11 justify-center self-start rounded-md border border-border px-4 disabled:opacity-50" disabled={busy} onPress={refresh}>
      <Text className="text-foreground">Refresh</Text>
    </Pressable>
    {error && <Text accessibilityRole="alert" className="text-destructive">{error}</Text>}
    {!error && !data && <Text className="text-muted-foreground">Loading accounts…</Text>}
    {data?.providers.length === 0 && <Text className="text-muted-foreground">{NO_ACCOUNTS}</Text>}
    {data?.providers.map(provider => <View key={provider.provider} className="gap-2">
      <Text accessibilityRole="header" className="text-lg font-semibold text-foreground">{provider.name}{provider.auto ? " · Auto" : ""}</Text>
      {provider.accounts.map(account => <AccountRow key={account.name} account={account} />)}
    </View>)}
    {facts.length > 0 && <View className="gap-2">
      <Text accessibilityRole="header" className="text-lg font-semibold text-foreground">Session usage</Text>
      {facts.map(fact => <View key={fact.label} className="flex-row justify-between gap-2"><Text className="text-muted-foreground">{fact.label}</Text><Text className="text-foreground tabular-nums">{fact.value}</Text></View>)}
      {totals && totals.priced < totals.reports && <Text className="text-xs text-muted-foreground">Some turns have no reported price.</Text>}
    </View>}
  </ScrollView>
}

export default function UsageScreen() {
  const { session } = useLocalSearchParams<{ session?: string }>()
  return <ServerScreen>{() => <Usage session={session} />}</ServerScreen>
}
