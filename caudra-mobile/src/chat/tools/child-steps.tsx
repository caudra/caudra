import { memo, useState, type ReactNode } from "react"
import { Text, View } from "react-native"

import { runsCalls } from "@/chat/child-calls"
import { currentStep, displacedHeader, historyOf, isDisplaced, phaseOf } from "@/chat/children/history"
import { childSessionOf, delegatedAt } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { earlierSteps } from "@/chat/children/words"
import { headerOf } from "@/chat/tools/model"
import { innerCalls, nestedHeader, parsedOutput, rowCalls, type NestedCall } from "@/chat/tools/nested"
import { MAX_NESTING, TOO_DEEP } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import type { ToolItem } from "@/chat/types"
import { useApp } from "@/store"
import { ActivityIcon, Fold, ToolLine } from "~/chat/tools/line"
import { icons, toolIcons } from "~/ui/icons"

const SHOWN_STEPS = 10
const NESTED_DEPTH = 2

type Place = { sessionId: string; childId: string; depth: number }

function DelegatedSteps({ sessionId, childId, depth, callId }: Place & { callId: string }) {
  const nested = useApp(state => {
    const session = state.sessions[sessionId]
    return session && delegatedAt(session, childSessionOf(session, childId), callId)
  })
  if (!nested || nested === childId || depth >= NESTED_DEPTH) return null
  return <ChildSteps sessionId={sessionId} childId={nested} depth={depth + 1} />
}

function StepLine({ line, calls, place, level = 0 }: { line: ReactNode; calls: NestedCall[]; place: Place; level?: number }) {
  const [open, setOpen] = useState(false)
  if (!calls.length) return <View className="min-h-6 flex-row">{line}</View>
  const failed = calls.filter(call => call.execution === "failed").length
  const summary = <View className="min-w-0 flex-1 flex-row items-center gap-1">
    {line}
    <Text className="text-xs text-muted-foreground">{`${calls.length} ${calls.length === 1 ? "call" : "calls"}`}</Text>
    {failed > 0 && <Text className="text-xs text-destructive">{`${failed} failed`}</Text>}
  </View>
  return <Fold line={summary} open={open} toggle={() => setOpen(!open)}>
    <InnerSteps calls={calls} place={place} level={level} />
  </Fold>
}

function InnerSteps({ calls, place, level }: { calls: NestedCall[]; place: Place; level: number }) {
  if (level >= MAX_NESTING) return <Text className="text-xs text-muted-foreground">{TOO_DEEP}</Text>
  return <View className={level === 0 && place.depth === 0 ? "gap-1 border-l border-border pl-1" : "gap-1"}>
    {calls.map((call, index) => (
      <View key={call.ranBy?.id ?? index} className="gap-1">
        <StepLine line={<ToolLine parts={nestedHeader(call, parsedOutput(call.output))} icon={toolIcons[toolEntry(null, call.tool).icon]} />} calls={innerCalls(call)} place={place} level={level + 1} />
        {call.tool === DELEGATING_TOOL && call.ranBy && <DelegatedSteps {...place} callId={call.ranBy.id} />}
      </View>
    ))}
  </View>
}

const CallStep = memo(function CallStep({ item, current, ...place }: Place & { item: ToolItem; current: boolean }) {
  const { call } = item
  const parts = headerOf(call)
  const displaced = isDisplaced(call, parts, current)
  const icon = toolIcons[toolEntry(call.structured?.card?.family, call.toolName).icon]
  return <View className="gap-1">
    <StepLine line={<ToolLine parts={displaced ? displacedHeader(call, parts) : parts} icon={icon} stateless={displaced} />} calls={runsCalls(call) ? rowCalls(item) : []} place={place} />
    {call.toolName === DELEGATING_TOOL && <DelegatedSteps {...place} callId={item.id} />}
  </View>
})

export function ChildSteps({ sessionId, childId, depth = 0 }: { sessionId: string; childId: string; depth?: number }) {
  const shown = useApp(state => state.sessions[sessionId]?.childConversations[childId]?.shown)
  const working = useApp(state => (state.sessions[sessionId]?.subagents.find(row => row.id === childId)?.state ?? "working") === "working")
  const { keys } = historyOf(shown)
  if (!shown || !keys.length) {
    if (depth) return null
    const empty = working ? "No steps yet." : "No steps recorded."
    return <Text className="text-xs text-muted-foreground">{shown ? empty : "Open the full transcript to see steps."}</Text>
  }
  const current = currentStep(shown, working)
  return <View className={depth === 1 ? "gap-1 border-l border-border pl-1" : "gap-1"}>
    {keys.length > SHOWN_STEPS && <Text className="text-xs text-muted-foreground">{earlierSteps(keys.length - SHOWN_STEPS)}</Text>}
    {keys.slice(-SHOWN_STEPS).map(key => {
      const item = shown.entities[key]
      if (item?.type === "tool") return <CallStep key={key} item={item} current={key === current} sessionId={sessionId} childId={childId} depth={depth} />
      const phase = phaseOf(shown, key, key === current)
      return phase && <View key={key} className="flex-row items-center gap-1.5">
        <ActivityIcon icon={phase.kind === "thought" ? icons.thinking : phase.kind === "reply" ? icons.chats : icons.grouping} running={phase.now} />
        <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">{phase.verb} {phase.target}</Text>
      </View>
    })}
  </View>
}
