import { useIsFocused } from "expo-router"
import { useEffect, useState } from "react"
import { ActivityIndicator, Text, View } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { useWatchedTranscript } from "@/chat/transcript"
import { useControl } from "@/headless/use-control"
import { remoteTitle } from "@/inbox/model"
import { useApp } from "@/store"
import { availabilityText, SHOW_COMMISSION, SHOW_WHOLE, WATCH_DETAIL } from "@/watch/presentation"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { MessageList } from "~/chat/message-list"
import { COMMISSION_DETAILS, CommissionPill, CommissionSheet } from "~/inbox/commission-row"
import { useForeground } from "~/terminal/use-foreground"
import { icons } from "~/ui/icons"

export function WatchScreen({ id }: { id: string }) {
  const focused = useIsFocused()
  const foreground = useForeground()
  const insets = useSafeAreaInsets()
  const shown = focused && foreground
  const watch = useApp((state) => state.inlineWatches[id])
  const watchInline = useApp((state) => state.watchInline)
  const showCommission = useApp((state) => state.showCommission)
  const scopeInlineWatch = useApp((state) => state.scopeInlineWatch)
  const source = useWatchedTranscript(id)
  const [details, setDetails] = useState(false)
  const { pending, run, said } = useControl()
  useEffect(() => shown ? watchInline(id) : undefined, [shown, watchInline, id])
  const loaded = watch !== undefined && watch.availability.kind !== "reading"
  useEffect(() => shown && loaded ? showCommission(id) : undefined, [shown, loaded, showCommission, id])
  if (!shown) return null
  if (!watch) return <View testID="watch-loading" className="flex-1 items-center justify-center bg-background"><ActivityIndicator /></View>
  const view = watch.view
  const status = availabilityText(watch.availability)
  return (
    <View className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
      <View className="gap-2 border-b border-border p-3">
        <View className="flex-row flex-wrap items-center gap-2">
          <Text accessibilityRole="header" className="shrink font-semibold text-foreground">{remoteTitle(view ?? { id, assignee_alias: null }, watch.machine)}</Text>
          {view && <CommissionPill commission={view} />}
        </View>
        <Text className="text-xs text-muted-foreground">{WATCH_DETAIL}</Text>
        <ErrorText text={watch.hubError} />
        {status && <View className="flex-row items-center gap-2">
          {watch.availability.kind === "reading" && <ActivityIndicator size="small" />}
          <Text className="text-sm text-muted-foreground">{status}</Text>
        </View>}
        <Buttons>
          {view && <SheetButton testID="watch-open-details" tone="outline" icon={icons.more} label={COMMISSION_DETAILS} onPress={() => setDetails(true)} />}
          {watch.target !== null && <SheetButton tone="ghost" label={watch.scope === "commission" ? SHOW_WHOLE : SHOW_COMMISSION} onPress={() => scopeInlineWatch(id, watch.scope === "commission" ? "whole" : "commission")} />}
        </Buttons>
      </View>
      <MessageList key={watch.channel} sessionId={view?.live?.session ?? ""} source={source} running={watch.availability.kind === "live"} />
      {details && view && <CommissionSheet testID="watch-details" commission={view} busy={pending} run={run} said={said} onClose={() => setDetails(false)} />}
    </View>
  )
}
