import { useEffect, useRef, useState } from "react"
import { Text, View } from "react-native"

import { childFacts, childUsage } from "@/chat/children/facts"
import { historyOf } from "@/chat/children/history"
import type { Standing } from "@/chat/children/standing"
import { formatElapsed } from "@/chat/clock"
import { percentOf, rateLabel, type PrefillProgress } from "@/chat/prefill"
import { panelTitle, progressText, todosBefore, todosOf, todoTip } from "@/chat/todos/model"
import { formatTokens } from "@/chat/turn/facts"
import type { Subagent } from "@/chat/types"
import type { PillTone } from "@/lib/state-tone"
import { prefillText, PROCESSING_PROMPT } from "@/status/prefill-words"
import { useApp } from "@/store"
import { Clock } from "~/chat/clock"
import { TodoSheet } from "~/chat/todo-sheet"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"

function standingTone({ tone, execution }: Standing): PillTone {
  if (tone === "failed") return "error"
  if (tone !== null) return "warn"
  if (execution === "running" || execution === "cancelling") return "busy"
  return execution === "succeeded" ? "ok" : "muted"
}

/** How a child stands, as a pill, live while it runs. */
export function StandingPill({ standing, testID }: { standing: Standing; testID?: string }) {
  return <StatusPill testID={testID} label={standing.word} tone={standingTone(standing)} live={standing.execution === "running"} />
}

export function ChildFacts({ sessionId, subagent }: { sessionId: string; subagent: Subagent }) {
  const steps = useApp(state => historyOf(state.sessions[sessionId]?.childConversations[subagent.id]?.shown).calls)
  const totals = useApp(state => state.sessions[sessionId]?.childConversations[subagent.id]?.live.totals)
  const working = subagent.state === "working"
  const facts = [...childFacts(subagent, steps), ...childUsage(subagent, totals)]
  if (!working && subagent.durationMs !== undefined) facts.push(formatElapsed(subagent.durationMs))
  return <View className="flex-row flex-wrap items-center gap-x-2">
    {facts.map((fact, index) => fact !== undefined && <Text key={index} className="text-xs text-muted-foreground">{fact}</Text>)}
    {working && subagent.startedAt !== undefined && <Clock since={subagent.startedAt} testID="child-clock" />}
  </View>
}

export function PrefillLine({ progress, rate }: { progress: PrefillProgress; rate: number | null }) {
  const { processed, total, cache } = progress
  const read = percentOf(processed, total)
  const cached = percentOf(Math.min(cache, processed), total)
  return <View className="min-w-0 flex-1" accessible accessibilityRole="progressbar" accessibilityLabel={PROCESSING_PROMPT}
    accessibilityValue={{ min: 0, max: 100, now: read, text: prefillText(progress) }}>
    <Text className="text-xs text-muted-foreground">{PROCESSING_PROMPT} · {formatTokens(processed)} / {formatTokens(total)}{rate !== null && ` · ${rateLabel(rate)}`}</Text>
    <View className="h-1 flex-row overflow-hidden rounded-full bg-muted">
      <View className="bg-muted-foreground" style={{ width: `${cached}%` }} />
      <View className="bg-primary" style={{ width: `${read - cached}%` }} />
    </View>
  </View>
}

export function ChildStrip({ sessionId, subagentId, label, working }: { sessionId: string; subagentId: string; label: string; working: boolean }) {
  const items = useApp(state => todosOf(state.sessions[sessionId], subagentId))
  const before = useApp(state => todosBefore(state.sessions[sessionId], subagentId))
  const readEarlier = useApp(state => state.readEarlier)
  const prefill = useApp(state => state.sessions[sessionId]?.childPrefill[subagentId])
  const [open, setOpen] = useState(false)
  const asked = useRef<number | null>(null)
  useEffect(() => {
    if (before === null || asked.current === before) return
    asked.current = before
    readEarlier(sessionId, subagentId)
  }, [before, readEarlier, sessionId, subagentId])
  if (!working && !items.length) return null
  const count = progressText(items)
  return <View className="min-h-6 flex-row items-center gap-2">
    {prefill?.progress && <PrefillLine progress={prefill.progress} rate={prefill.rate.perSecond} />}
    {items.length > 0 && <IconButton testID="child-todo-chip" icon={icons.todos} label={panelTitle(items, label)} chipLabel={count} selected={open} hint={todoTip(items, label)} onPress={() => setOpen(true)} />}
    {open && items.length > 0 && <TodoSheet task={label} items={items} onClose={() => setOpen(false)} />}
  </View>
}
