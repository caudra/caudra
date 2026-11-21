import { router } from "expo-router"
import { useContext, useState } from "react"
import { Text, View } from "react-native"

import { WORKFLOW_FEATURE } from "@/acp/controls"
import { formatElapsed } from "@/chat/clock"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { AGENTS, NO_COMMISSIONS, NO_TASKS, phaseLine, taskIds, taskOutput, workflowUsage } from "@/chat/tools/bodies"
import type { OutputOf } from "@/chat/tools/output"
import { ServicesContext } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { errorMessage } from "@/lib/error-message"
import { ACTIVE_STATES, LIST_FEATURE, stopTaskText, TRANSCRIPT_FEATURE } from "@/orchestration/model"
import { sessionFeatures, useApp } from "@/store"
import { WATCH } from "@/watch/presentation"
import { conversationOf } from "~/chat/background-sheet"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { BODY, BodyButton, CARD, Details, Entries, JsonBlock, MUTED, WORD_SEPARATOR, type BodyProps } from "~/chat/tools/kit"
import { useCommission, type PeerCommission } from "~/inbox/commission"
import { Markdown } from "~/markdown/markdown"
import { MONO } from "~/markdown/fonts"
import { watchHref } from "~/navigation/routes"

export const OPEN_IN_TASKS = "Open in Tasks"
const NO_SUBAGENTS: readonly Subagent[] = []
const NO_FEATURES: readonly string[] = []

type TaskCard = OutputOf<"Tasks">[number]

/** The session the rows belong to, and the features it lists. */
function useRowSession(): { sessionId: string; features: readonly string[] } {
  const sessionId = useContext(RowScopeContext)?.sessionId ?? ""
  const features = useApp((state) => (sessionId === "" ? NO_FEATURES : sessionFeatures(state, sessionId)))
  return { sessionId, features }
}

/** What the background sheet offers of a task the tool listed: the session's
 * task list, the child's conversation, and a stop while it runs. */
function TaskActions({ task }: { task: TaskCard }) {
  const { stopChild } = useContext(ServicesContext)
  const open = useContext(OpenSheet)
  const { sessionId, features } = useRowSession()
  const subagents = useApp((state) => state.sessions[sessionId]?.subagents ?? NO_SUBAGENTS)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const child = conversationOf(task, subagents, features.includes(TRANSCRIPT_FEATURE))
  const stop = (stopping: NonNullable<typeof stopChild>) => {
    setBusy(true)
    setError(null)
    stopping(task.task_id, task.kind === "shell" ? "task" : "subagent")
      .catch((failure: unknown) => setError(errorMessage(failure)))
      .finally(() => setBusy(false))
  }
  return (
    <>
      <View className="flex-row flex-wrap gap-x-4">
        {features.includes(LIST_FEATURE) && <BodyButton label={OPEN_IN_TASKS} onPress={() => open({ kind: "background" })} />}
        {child !== null && <BodyButton label={OPEN_CONVERSATION} onPress={() => open({ kind: "child", subagentId: child })} />}
        {stopChild && ACTIVE_STATES.has(task.state) && <BodyButton label={stopTaskText(task, busy)} disabled={busy} onPress={() => stop(stopChild)} />}
      </View>
      {error && <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>}
    </>
  )
}

export function TasksBody({ value }: BodyProps<OutputOf<"Tasks">>) {
  if (value.length === 0) return <Text className={BODY}>{NO_TASKS}</Text>
  return (
    <Entries entries={value}>
      {(task) => (
        <View key={task.invocation_id} testID="task-card" className={CARD}>
          <View className="flex-row justify-between gap-2">
            <Text selectable className={`min-w-0 flex-1 ${BODY}`}>{task.label}</Text>
            <Text className={MUTED}>{task.state}</Text>
          </View>
          <Text selectable style={MONO} className={MUTED}>{taskIds(task)}</Text>
          {task.duration_ms !== undefined && <Text className={BODY}>{formatElapsed(task.duration_ms)}</Text>}
          {task.result_preview ? <Markdown text={task.result_preview} /> : null}
          {task.reports?.map((report, index) => (
            <Markdown key={index} text={report} />
          ))}
          {task.output_ref && (
            <Text className={BODY}>
              {`${taskOutput(task.output_ref)}${WORD_SEPARATOR}`}
              <Text style={MONO} className="text-muted-foreground">{task.output_ref.id}</Text>
            </Text>
          )}
          <TaskActions task={task} />
        </View>
      )}
    </Entries>
  )
}

/** A workflow run: its state, what it spent, its phases with those it reached marked, its log, and its result. */
export function WorkflowBody({ value }: BodyProps<OutputOf<"WorkflowRun">>) {
  const open = useContext(OpenSheet)
  const { features } = useRowSession()
  return (
    <View className="gap-1">
      <View className="flex-row justify-between gap-2">
        <Text selectable className="min-w-0 flex-1 text-sm font-medium text-foreground">{value.display_name}</Text>
        <Text testID="workflow-status" className={value.status === "failed" ? "text-xs text-destructive" : MUTED}>{value.status}</Text>
      </View>
      <Text className={BODY}>{workflowUsage(value)}</Text>
      <View className="flex-row flex-wrap gap-2">
        {value.phases.map((phase) => (
          <Text key={phase} className={phase === value.phase ? "text-sm font-medium text-foreground" : "text-sm text-muted-foreground"}>
            {phaseLine(value, phase)}
          </Text>
        ))}
      </View>
      {value.pause_message ? <Text className={BODY}>{value.pause_message}</Text> : null}
      {value.error ? <Text selectable className="text-sm text-destructive">{value.error}</Text> : null}
      <Entries entries={value.logs}>
        {(log, index) => (
          <Text key={index} selectable className={BODY}>
            {log.message}
          </Text>
        )}
      </Entries>
      {value.result_preview ? <Markdown text={value.result_preview} /> : null}
      {value.roster.length > 0 && (
        <Details id={AGENTS} title={AGENTS}>
          <JsonBlock value={value.roster} />
        </Details>
      )}
      {features.includes(WORKFLOW_FEATURE) && <BodyButton label={OPEN_IN_TASKS} onPress={() => open({ kind: "background" })} />}
    </View>
  )
}

/** Commission `id` as a chat shows it: who works on it and where, its state,
 * the latest word on it, and the way to watch its live work. The hub's copy,
 * read again while the card shows, stands in for the one a tool `saw`. */
function CommissionCard({ id, saw, notes }: { id: string; saw: PeerCommission; notes?: readonly { body: string }[] }) {
  const shown = useCommission(id, saw, notes)
  if (shown === null) return null
  return (
    <View testID="commission-card" className={CARD}>
      <View className="flex-row flex-wrap items-center justify-between gap-2">
        <Text selectable className="min-w-0 flex-1 text-sm font-medium text-foreground">{shown.assignee}</Text>
        <Text className={MUTED}>{STATE_LABELS[shown.state]}</Text>
      </View>
      <Text selectable style={MONO} className={MUTED}>{`${id}${WORD_SEPARATOR}${UNTRUSTED}`}</Text>
      {shown.note ? <Text selectable numberOfLines={3} className={BODY}>{shown.note}</Text> : null}
      {shown.watchable && <BodyButton label={WATCH} onPress={() => router.push(watchHref(id))} />}
    </View>
  )
}

export function PeersBody({ value }: BodyProps<OutputOf<"Peers">>) {
  if (value.kind === "commission") return <CommissionCard id={value.commission.id} saw={value.commission} notes={value.notes} />
  if (value.kind === "commissions") {
    if (value.commissions.length === 0) return <Text className={BODY}>{NO_COMMISSIONS}</Text>
    return <Entries entries={value.commissions}>{(commission) => <CommissionCard key={commission.id} id={commission.id} saw={commission} />}</Entries>
  }
  return (
    <>
      <Text className="text-sm font-medium text-foreground">{value.kind}</Text>
      <JsonBlock value={value} />
    </>
  )
}
