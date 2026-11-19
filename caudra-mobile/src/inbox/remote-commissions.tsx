import { router, useIsFocused } from "expo-router"
import { useEffect } from "react"
import { Text, View } from "react-native"

import { useRequestedCommissions } from "@/headless/use-requested-commissions"
import { assigneeOn, latestNote, STATE_LABELS, UNTRUSTED, watchable } from "@/inbox/model"
import { useApp } from "@/store"
import { placeOf } from "@/watch/machine"
import { REMOTE_COMMISSIONS, WATCH } from "@/watch/presentation"
import { SheetButton } from "~/asks/controls"
import { watchHref } from "~/navigation/routes"
import { useForeground } from "~/terminal/use-foreground"

function RemoteCommission({ id, onClose }: { id: string; onClose: () => void }) {
  const view = useApp((state) => state.commissionViews[id])
  const listing = useApp((state) => state.nodeListing)
  const showCommission = useApp((state) => state.showCommission)
  useEffect(() => showCommission(id), [id, showCommission])
  const note = view && latestNote(view)
  return (
    <View className="gap-1 rounded-lg border border-border p-3">
      {view && <Text className="font-semibold text-foreground">{assigneeOn(view, placeOf(view, listing).machine)}</Text>}
      <Text className="text-xs text-muted-foreground">{id} · {UNTRUSTED}</Text>
      {view && <Text className="text-sm text-foreground">{STATE_LABELS[view.state]}</Text>}
      {note && <Text numberOfLines={3} className="text-sm text-muted-foreground">{note}</Text>}
      {view && watchable(view) && <SheetButton label={WATCH} onPress={() => { onClose(); router.push(watchHref(id)) }} />}
    </View>
  )
}

function Requested({ sessionId, onClose }: { sessionId: string; onClose: () => void }) {
  const ids = useRequestedCommissions(sessionId)
  if (ids.length === 0) return null
  return (
    <View className="gap-2">
      <Text accessibilityRole="header" className="font-semibold text-foreground">{REMOTE_COMMISSIONS}</Text>
      {ids.map((id) => <RemoteCommission key={id} id={id} onClose={onClose} />)}
    </View>
  )
}

export function RemoteCommissions({ sessionId, onClose }: { sessionId: string; onClose: () => void }) {
  const focused = useIsFocused()
  const foreground = useForeground()
  return focused && foreground ? <Requested key={sessionId} sessionId={sessionId} onClose={onClose} /> : null
}
