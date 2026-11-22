import { useContext } from "react"
import { Pressable, Text, View } from "react-native"

import { delegatedAt } from "@/chat/children/session"
import { childAsking, childStanding } from "@/chat/children/standing"
import { CHILD_DETAILS, conversationLabel, OPEN_CONVERSATION } from "@/chat/children/words"
import { taskWaiting, useApp } from "@/store"
import { ChildFacts, StandingPill } from "~/chat/child-details"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { Details } from "~/chat/tools/kit"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** The child the delegating call `callId` started, in the session the rows
 * belong to, as a card: how it stands, what it does now or how it failed,
 * the way into its conversation, and what it used under Details. */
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
  const doing = subagent?.state === "working" ? subagent.activity : null
  const failure = subagent?.state === "failed" ? subagent.error : null
  return (
    <View testID="delegated" className="ml-5 gap-1 rounded-md border border-border px-3 py-2">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.subagent} size="sm" className="text-muted-foreground" />
        <Text numberOfLines={1} className="min-w-0 flex-1 text-sm font-medium text-foreground">{label}</Text>
        <StandingPill testID="child-standing" standing={standing} />
      </View>
      {doing && <Text testID="child-doing" numberOfLines={1} className="text-xs text-muted-foreground">{doing}</Text>}
      {failure && <Text testID="child-failure" selectable className="text-sm text-destructive">{failure}</Text>}
      <Pressable
        testID="open-child"
        accessibilityRole="button"
        accessibilityLabel={conversationLabel(label)}
        accessibilityHint={OPEN_CONVERSATION}
        onPress={() => open({ kind: "child", subagentId: childId })}
        className="min-h-11 flex-row items-center gap-1 self-start"
      >
        <Text className="text-sm text-primary">{OPEN_CONVERSATION}</Text>
        <Icon icon={icons.forward} size="sm" className="text-primary" />
      </Pressable>
      {subagent && (
        <Details id={`delegated:${childId}`} title={CHILD_DETAILS}>
          <ChildFacts sessionId={sessionId} subagent={subagent} />
        </Details>
      )}
    </View>
  )
}
