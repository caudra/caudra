import { router, useIsFocused } from "expo-router"
import { Text, View } from "react-native"

import { useRequestedCommissions } from "@/headless/use-requested-commissions"
import { STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { REMOTE_COMMISSIONS, WATCH } from "@/watch/presentation"
import { SheetButton } from "~/asks/controls"
import { useCommission } from "~/inbox/commission"
import { watchHref } from "~/navigation/routes"
import { useForeground } from "~/terminal/use-foreground"

function RemoteCommission({ id, onClose }: { id: string; onClose: () => void }) {
  const shown = useCommission(id)
  return (
    <View className="gap-1 rounded-lg border border-border p-3">
      {shown && <Text className="font-semibold text-foreground">{shown.assignee}</Text>}
      <Text className="text-xs text-muted-foreground">{id} · {UNTRUSTED}</Text>
      {shown && <Text className="text-sm text-foreground">{STATE_LABELS[shown.state]}</Text>}
      {shown?.note && <Text numberOfLines={3} className="text-sm text-muted-foreground">{shown.note}</Text>}
      {shown?.watchable && <SheetButton label={WATCH} onPress={() => { onClose(); router.push(watchHref(id)) }} />}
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
