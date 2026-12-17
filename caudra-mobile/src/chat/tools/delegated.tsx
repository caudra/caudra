import { useContext, useState } from "react"
import { Pressable, Text, View } from "react-native"

import { historyOf } from "@/chat/children/history"
import { delegatedAt } from "@/chat/children/session"
import { childAsking, childEnding, childStanding, DELEGATING_TOOL } from "@/chat/children/standing"
import { BRIEF, CHILD_DETAILS, conversationLabel, ENDINGS, OPEN_CONVERSATION, OUTPUT_SCHEMA, returnsText, STRUCTURED } from "@/chat/children/words"
import { outputSchemaOf, returningTail, schemaFields } from "@/chat/tools/output-schema"
import type { Subagent } from "@/chat/types"
import { GUIDANCE_CAME_BACK } from "@/composer/task-lanes"
import { GUIDE_FEATURE, GUIDE_FIELD } from "@/orchestration/model"
import { returnedOf, sessionFeatures, taskWaiting, useApp } from "@/store"
import { ChildFacts, StandingPill } from "~/chat/child-details"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { ChildSteps } from "~/chat/tools/child-steps"
import { JsonBlock } from "~/chat/tools/kit"
import { CodeBlock } from "~/markdown/code-block"
import { Markdown } from "~/markdown/markdown"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const ACTIVITY = "Activity"
const RESULTS = "Results"
const TABS = [ACTIVITY, BRIEF, CHILD_DETAILS, RESULTS] as const
const RETURNING_LINES = 8

type Child = { sessionId: string; childId: string }

function Details({ sessionId, subagent, input }: { sessionId: string; subagent?: Subagent; input: unknown }) {
  const schema = outputSchemaOf({ toolName: DELEGATING_TOOL, rawInput: input })
  const fields = schema && schemaFields(schema)
  return <>
    {subagent && <ChildFacts sessionId={sessionId} subagent={subagent} />}
    {schema && <>
      <Text className="text-xs text-muted-foreground">{STRUCTURED}{fields && ` · ${returnsText(fields)}`}</Text>
      <Text className="text-sm font-medium text-foreground">{OUTPUT_SCHEMA}</Text>
      <JsonBlock value={schema} />
    </>}
    {!subagent && !schema && <Text className="text-xs text-muted-foreground">No details available.</Text>}
  </>
}

function Results({ sessionId, childId, working, ending }: Child & { working: boolean; ending: ReturnType<typeof childEnding> }) {
  const tail = useApp(state => {
    if (!working) return null
    const shown = state.sessions[sessionId]?.childConversations[childId]?.shown
    const item = shown?.entities[historyOf(shown).lastCall ?? ""]
    return item?.type === "tool" ? returningTail(item.call, RETURNING_LINES) : null
  })
  if (!tail && !ending?.text) return <Text className="text-xs text-muted-foreground">{working ? "No results yet." : "No results returned."}</Text>
  return <>
    {ending?.title === ENDINGS.update && <Text className="text-xs text-muted-foreground">{ending.title}</Text>}
    {ending?.text && <Markdown text={ending.text} />}
    {tail && <CodeBlock text={tail} language="json" />}
  </>
}

function Card({ sessionId, childId, input }: Child & { input: unknown }) {
  const open = useContext(OpenSheet)
  const subagent = useApp(state => state.sessions[sessionId]?.subagents.find(row => row.id === childId))
  const asking = useApp(state => childAsking(state.sessions[sessionId], childId))
  const waiting = useApp(state => taskWaiting(state, sessionId, childId))
  const guides = useApp(state => sessionFeatures(state, sessionId).includes(GUIDE_FEATURE))
  const returned = useApp(state => !!returnedOf(state, sessionId, childId)?.length)
  const standing = childStanding(subagent, asking, waiting)
  const label = subagent?.label || childId
  const working = !subagent || subagent.state === "working"
  const ending = subagent ? childEnding(subagent) : null
  const [inspection, setInspection] = useState<typeof TABS[number]>()
  const tab = inspection ?? (working ? ACTIVITY : RESULTS)
  return (
    <View testID="delegated" className="gap-1 rounded-lg border border-border px-3 py-2">
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.subagent} size="sm" className="text-muted-foreground" />
        <Text numberOfLines={2} className="min-w-0 flex-1 text-sm font-medium text-foreground">{label}</Text>
        <StandingPill testID="child-standing" standing={standing} />
      </View>
      {working && subagent?.activity && <Text testID="child-doing" numberOfLines={1} className="text-xs text-muted-foreground">{subagent.activity}</Text>}
      {returned && <Text className="text-xs text-muted-foreground">{GUIDANCE_CAME_BACK}</Text>}
      {subagent?.error && <Text testID="child-failure" selectable className="text-sm text-destructive">{subagent.error}</Text>}
      <View className="flex-row flex-wrap items-center justify-between gap-x-2">
        <Pressable testID="open-child" accessibilityRole="button" accessibilityLabel={conversationLabel(label)} accessibilityHint={OPEN_CONVERSATION}
          onPress={() => open({ kind: "child", subagentId: childId })} className="min-h-11 flex-row items-center gap-1 active:opacity-60">
          <Text className="text-sm font-medium text-primary">Full transcript</Text>
          <Icon icon={icons.forward} size="sm" className="text-primary" />
        </Pressable>
        {guides && subagent?.state === "working" && !subagent.stopping && (
          <Pressable accessibilityRole="button" accessibilityLabel={GUIDE_FIELD} onPress={() => open({ kind: "child", subagentId: childId, focusGuide: true })}
            className="min-h-11 flex-row items-center gap-1 rounded-md bg-accent px-3 active:opacity-60">
            <Icon icon={icons.guide} size="sm" className="text-primary" />
            <Text className="text-sm font-medium text-primary">Guide</Text>
          </Pressable>
        )}
      </View>
      {tab !== RESULTS && ending?.title === ENDINGS.blocked && ending.text && <Markdown text={ending.text} />}
      <View accessibilityRole="tablist" className="flex-row flex-wrap rounded-md bg-muted">
        {TABS.map(name => (
          <Pressable key={name} accessibilityRole="tab" accessibilityState={{ selected: tab === name }} onPress={() => setInspection(working && name === ACTIVITY ? undefined : name)}
            className={`min-h-11 grow items-center justify-center rounded-md px-1 active:opacity-60 ${tab === name ? "bg-accent" : ""}`}>
            <Text className={`text-xs font-medium ${tab === name ? "text-primary" : "text-muted-foreground"}`}>{name}</Text>
          </Pressable>
        ))}
      </View>
      {tab === ACTIVITY && <ChildSteps sessionId={sessionId} childId={childId} />}
      {tab === BRIEF && (subagent?.prompt ? <Markdown text={subagent.prompt} /> : <Text className="text-xs text-muted-foreground">No brief available.</Text>)}
      {tab === CHILD_DETAILS && <Details sessionId={sessionId} subagent={subagent} input={input} />}
      {tab === RESULTS && <Results sessionId={sessionId} childId={childId} working={working} ending={ending} />}
    </View>
  )
}

export function Delegated({ callId, input }: { callId: string; input: unknown }) {
  const scope = useContext(RowScopeContext)
  const childId = useApp(state => {
    if (!scope) return undefined
    const session = state.sessions[scope.sessionId]
    return session && delegatedAt(session, scope.callSessionId, callId)
  })
  return scope && childId !== undefined ? <Card key={`${scope.sessionId}:${childId}`} sessionId={scope.sessionId} childId={childId} input={input} /> : null
}
