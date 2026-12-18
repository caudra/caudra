import { useMemo, useState } from "react"
import { ActivityIndicator, FlatList, Pressable, RefreshControl, Text, TextInput, View } from "react-native"

import type { AppSummary } from "@/apps/api"
import { byHealth, needsAttention } from "@/apps/attention"
import { HEALTH, lastRunText, nextTriggerText } from "@/apps/text"
import { useAppsListing } from "@/headless/use-apps"
import { useApp } from "@/store"
import { APP_ICON, AppSheet, RETRY } from "~/apps/app-sheet"
import { AppWindow } from "~/apps/app-frame"
import { NativeAppFrame } from "../../modules/app-frame"
import type { ServerConnection } from "~/servers/connection"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"
import { StatusPill } from "~/ui/status-pill"
import { useVisible } from "~/usage/visible"

export const SEARCH_APPS = "Search apps"
export const CLEAR_SEARCH = "Clear search"
export const NO_APPS = "No apps yet. Ask the agent in a session to make one. Apps it publishes show here."
export const NO_MATCHES = "No app matches your search."
export const LOADING_APPS = "Loading apps…"
export const HAS_UI = "UI"

/** How many apps the server runs, and how many wait on the user. */
export function countText(total: number, attention: number): string {
  const apps = `${total} ${total === 1 ? "app" : "apps"}`
  return attention === 0 ? apps : `${apps} · ${attention} ${attention === 1 ? "needs" : "need"} attention`
}

/** Whether `app`'s name, description or a tool's name holds `words`, ignoring case. */
export function matchesApp(app: Pick<AppSummary, "name" | "description" | "tools">, words: string): boolean {
  const query = words.trim().toLowerCase()
  return query === "" || [app.name, app.description, ...app.tools.map((tool) => tool.name)].some((text) => text.toLowerCase().includes(query))
}

function activityText(app: AppSummary): string {
  return [lastRunText(app), app.next_fire !== null && nextTriggerText(app.next_fire)].filter(Boolean).join(" · ")
}

function AppRow({ app, onPress, settings }: { app: AppSummary; onPress: () => void; settings: () => void }) {
  const { label, tone } = HEALTH[app.health]
  return (
    <View className="flex-row items-center border-b border-border pr-2">
      <Pressable testID={`app-${app.name}`} accessibilityRole="button" accessibilityLabel={`Open ${app.name}`} accessibilityHint={label} onPress={onPress} className="min-w-0 flex-1 flex-row items-center gap-3 px-4 py-3 active:bg-accent">
        <Icon icon={APP_ICON} size="sm" className="text-muted-foreground" />
        <View className="min-w-0 flex-1 gap-0.5">
          <View className="flex-row flex-wrap items-center gap-1.5">
            <Text className="shrink text-sm font-medium text-foreground">{app.name}</Text>
            <StatusPill testID={`app-health-${app.name}`} label={label} tone={tone} />
            {app.ui && <StatusPill label={HAS_UI} tone="muted" />}
          </View>
          {app.description !== "" && <Text numberOfLines={2} className="text-sm text-muted-foreground">{app.description}</Text>}
          <Text numberOfLines={1} className="text-xs text-muted-foreground">{activityText(app)}</Text>
        </View>
      </Pressable>
      <IconButton testID={`app-settings-${app.name}`} label={`Settings for ${app.name}`} icon={icons.settings} size="sm" onPress={settings} />
    </View>
  )
}

export function Apps({ media }: { media: ServerConnection["media"] }) {
  const visible = useVisible()
  const { listing, error } = useAppsListing(visible)
  const refresh = useApp((state) => state.refreshApps)
  const [words, setWords] = useState("")
  const [open, setOpen] = useState<{ name: string; settings: boolean } | null>(null)
  const selected = listing?.find(app => app.name === open?.name)
  const close = () => setOpen(null)
  const [refreshing, setRefreshing] = useState(false)
  const shown = useMemo(() => byHealth(listing ?? []).filter((app) => matchesApp(app, words)), [listing, words])

  async function pull() {
    setRefreshing(true)
    try {
      await refresh()
    } finally {
      setRefreshing(false)
    }
  }

  const empty = listing === null
    ? error === null && <ActivityIndicator testID="apps-loading" accessibilityLabel={LOADING_APPS} className="p-8" />
    : <EmptyState testID="apps-empty" icon={listing.length === 0 ? APP_ICON : icons.search} text={listing.length === 0 ? NO_APPS : NO_MATCHES} />

  return (
    <View className="flex-1 bg-background">
      {error !== null && <Notice testID="apps-error" tone="danger" className={SCREEN_NOTICE} text={error} action={<Button testID="apps-retry" icon={icons.retry} label={RETRY} onPress={() => void refresh()} />} />}
      {listing !== null && listing.length > 0 && <>
        <View className="flex-row items-center gap-2 border-b border-border px-4">
          <Icon icon={icons.search} size="sm" className="text-muted-foreground" />
          <TextInput testID="apps-search" accessibilityLabel={SEARCH_APPS} placeholder={SEARCH_APPS} placeholderTextColorClassName="accent-muted-foreground"
            value={words} onChangeText={setWords} returnKeyType="search" autoCorrect={false} autoCapitalize="none" className="min-h-[44px] flex-1 text-base text-foreground" />
          {words !== "" && <IconButton icon={icons.deny} size="sm" label={CLEAR_SEARCH} onPress={() => setWords("")} />}
        </View>
        <Text testID="apps-count" className="px-4 pt-2 text-xs text-muted-foreground">{countText(listing.length, listing.filter(needsAttention).length)}</Text>
      </>}
      <FlatList
        data={shown}
        keyExtractor={(app) => app.name}
        renderItem={({ item }) => <AppRow app={item} onPress={() => setOpen({ name: item.name, settings: false })} settings={() => setOpen({ name: item.name, settings: true })} />}
        ListEmptyComponent={empty || undefined}
        keyboardShouldPersistTaps="handled"
        contentContainerClassName="pb-4"
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void pull()} />}
      />
      {open && (!open.settings && selected?.ui && NativeAppFrame
        ? visible && <AppWindow app={selected} media={media} close={close} settings={() => setOpen({ ...open, settings: true })} />
        : <AppSheet name={open.name} toolsOnly={!open.settings} onClose={close} />)}
    </View>
  )
}
