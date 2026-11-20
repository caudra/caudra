import { useContext } from "react"
import { Pressable, Text, View } from "react-native"

import { delegatedAt } from "@/chat/children/session"
import { childAsking, childStanding } from "@/chat/children/standing"
import { conversationLabel, OPEN_CONVERSATION } from "@/chat/children/words"
import { taskWaiting, useApp } from "@/store"
import { ChildFacts } from "~/chat/child-details"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { TONE_CLASSES } from "~/chat/tools/line"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** The child the delegating call `callId` started, in the session the rows
 * belong to: how it stands, how long it has run and what it used, and the
 * way into its conversation. */
export function Delegated({ callId }: { callId: string }) {
  const open = useContext(OpenSheet)
  const scope = useContext(RowScopeContext)
  const childId = useApp((state) => {
    if (scope === null) return undefined
    const session = state.sessions[scope.sessionId]
    return session && delegatedAt(session, scope.callSessionId, callId)
  })
  const sessionId = scope?.sessionId ?? ""
  const subagent = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === childId))
  const asking = useApp((state) => childId !== undefined && childAsking(state.sessions[sessionId], childId))
  const waiting = useApp((state) => (childId === undefined ? null : taskWaiting(state, sessionId, childId)))
  if (childId === undefined) return null
  const standing = childStanding(subagent, asking, waiting)
  const label = subagent?.label || childId
  return (
    <Pressable
      testID="open-child"
      accessibilityRole="button"
      accessibilityLabel={conversationLabel(label)}
      accessibilityHint={OPEN_CONVERSATION}
      onPress={() => open({ kind: "child", subagentId: childId })}
      className="ml-5 min-h-11 flex-row items-center gap-2 rounded-md border border-border px-3"
    >
      <Icon icon={icons.subagent} size="sm" className="text-muted-foreground" />
      <View className="min-w-0 flex-1 py-1">
        <Text testID="child-standing" numberOfLines={1} className={`text-sm ${standing.tone === null ? "text-muted-foreground" : TONE_CLASSES[standing.tone]}`}>
          {standing.word}
        </Text>
        {subagent && <ChildFacts sessionId={sessionId} subagent={subagent} />}
      </View>
      <Text className="text-sm text-primary">{OPEN_CONVERSATION}</Text>
      <Icon icon={icons.forward} size="sm" className="text-primary" />
    </Pressable>
  )
}
