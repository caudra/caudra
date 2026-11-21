import { useIsFocused } from "expo-router"
import { useEffect, useState } from "react"
import { Text, View } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { useWatchedTranscript } from "@/chat/transcript"
import { useControl } from "@/headless/use-control"
import { remoteTitle, STATE_LABELS } from "@/inbox/model"
import { useApp } from "@/store"
import { availabilityText, SHOW_COMMISSION, SHOW_WHOLE, WATCH_DETAIL } from "@/watch/presentation"
import { BottomSheet, Buttons, ErrorText, SaidLine, SheetButton, SheetTitle } from "~/asks/controls"
import { MessageList } from "~/chat/message-list"
import { CommissionRow } from "~/inbox/inbox-screen"
import { useForeground } from "~/terminal/use-foreground"

const DETAILS = "Commission details"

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
  if (!shown || !watch) return null
  const view = watch.view
  const status = availabilityText(watch.availability)
  return (
    <View className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
      <View className="gap-2 border-b border-border p-3">
        <Text accessibilityRole="header" className="font-semibold text-foreground">{remoteTitle(view ?? { id, assignee_alias: null }, watch.machine)}</Text>
        <Text className="text-sm text-muted-foreground">{WATCH_DETAIL}</Text>
        {view && <Text className="text-sm text-foreground">{STATE_LABELS[view.state]}</Text>}
        <ErrorText text={watch.hubError} />
        {status && <Text className="text-sm text-muted-foreground">{status}</Text>}
        <Buttons>
          {watch.target !== null && <SheetButton label={watch.scope === "commission" ? SHOW_WHOLE : SHOW_COMMISSION} onPress={() => scopeInlineWatch(id, watch.scope === "commission" ? "whole" : "commission")} />}
          {view && <SheetButton label={DETAILS} onPress={() => setDetails(true)} />}
        </Buttons>
      </View>
      <MessageList key={watch.channel} sessionId={view?.live?.session ?? ""} source={source} running={watch.availability.kind === "live"} />
      {details && view && (
        <CommissionRow commission={view} busy={pending} run={run} renderDetails={(body, actions) => (
          <BottomSheet testID="watch-details" visible onClose={() => setDetails(false)} header={<SheetTitle>{DETAILS}</SheetTitle>} footer={actions}>
            {body}
            <SaidLine said={said} />
          </BottomSheet>
        )} />
      )}
    </View>
  )
}
