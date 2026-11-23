import { router } from "expo-router"
import { useContext, useState } from "react"
import { Text, View } from "react-native"

import { WORKFLOW_FEATURE } from "@/acp/controls"
import { formatElapsed } from "@/chat/clock"
import { CHILD_DETAILS, OPEN_CONVERSATION } from "@/chat/children/words"
import { AGENTS, NO_COMMISSIONS, NO_TASKS, phaseLine, taskIds, taskOutput, workflowUsage } from "@/chat/tools/bodies"
import type { OutputOf } from "@/chat/tools/output"
import { ServicesContext } from "@/chat/transcript"
import { STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { errorMessage } from "@/lib/error-message"
import { ACTIVE_STATES, LIST_FEATURE, stopTaskText, TRANSCRIPT_FEATURE } from "@/orchestration/model"
import { sessionFeatures, useApp } from "@/store"
import { WATCH } from "@/watch/presentation"
import { conversationOf } from "@/orchestration/target"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { TaskState } from "~/chat/task-state"
import { BODY, BodyButton, CARD, Details, Entries, JsonBlock, MUTED, WORD_SEPARATOR, type BodyProps } from "~/chat/tools/kit"
import { useCommission, type PeerCommission } from "~/inbox/commission"
import { Markdown } from "~/markdown/markdown"
import { MONO } from "~/markdown/fonts"
import { watchHref } from "~/navigation/routes"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const OPEN_IN_TASKS = "Open in Tasks"
const NO_FEATURES: readonly string[] = []
const FAILED = "failed"
const SHELL_KIND = "shell"

type TaskCard = OutputOf<"Tasks">[number]

/** The session the rows belong to, and the features it lists. */
function useRowSession(): { sessionId: string; features: readonly string[] } {
  const sessionId = useContext(RowScopeContext)?.sessionId ?? ""
  const features = useApp((state) => (sessionId === "" ? NO_FEATURES : sessionFeatures(state, sessionId)))
  return { sessionId, features }
}

/** The way into a task the tool listed, its child's conversation where it
 * has one, else the session's task list at it, and a stop while it runs. */
function TaskActions({ task }: { task: TaskCard }) {
  const { stopChild } = useContext(ServicesContext)
  const open = useContext(OpenSheet)
  const { sessionId, features } = useRowSession()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const child = useApp((state) => conversationOf(task, state.sessions[sessionId], features.includes(TRANSCRIPT_FEATURE)))
  const stop = (stopping: NonNullable<typeof stopChild>) => {
    setBusy(true)
    setError(null)
    stopping(task.task_id, task.kind === SHELL_KIND ? "task" : "subagent")
      .catch((failure: unknown) => setError(errorMessage(failure)))
      .finally(() => setBusy(false))
  }
  return (
    <>
      <View className="flex-row flex-wrap gap-x-4">
        {child !== null ? (
          <BodyButton label={OPEN_CONVERSATION} onPress={() => open({ kind: "child", subagentId: child, task })} />
        ) : (
          features.includes(LIST_FEATURE) && <BodyButton label={OPEN_IN_TASKS} onPress={() => open({ kind: "background", at: { kind: "task", taskId: task.task_id } })} />
        )}
        {stopChild && ACTIVE_STATES.has(task.state) && <BodyButton label={stopTaskText(task, busy)} disabled={busy} onPress={() => stop(stopChild)} />}
      </View>
      {error && <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>}
    </>
  )
}

/** A task the tool listed, as a card: its kind, label and state, its latest
 * word, how it failed, the way into it, and the rest under Details. */
function TaskCardView({ task }: { task: TaskCard }) {
  const failed = task.state === FAILED
  const latest = task.reports?.at(-1) ?? (failed ? undefined : task.result_preview)
  return (
    <View testID="task-card" className={CARD}>
      <View className="flex-row items-center gap-2">
        <Icon icon={task.kind === SHELL_KIND ? icons.shell : icons.subagent} size="sm" className="text-muted-foreground" />
        <Text selectable numberOfLines={1} className={`min-w-0 flex-1 font-medium ${BODY}`}>{task.label}</Text>
        <TaskState state={task.state} />
      </View>
      {latest ? <Text testID="task-latest" numberOfLines={1} className={MUTED}>{latest}</Text> : null}
      {failed && task.result_preview ? <Text selectable className="text-sm text-destructive">{task.result_preview}</Text> : null}
      <TaskActions task={task} />
      <Details id={`task:${task.invocation_id}`} title={CHILD_DETAILS}>
        <Text selectable style={MONO} className={MUTED}>{taskIds(task)}</Text>
        {task.duration_ms !== undefined && <Text className={BODY}>{formatElapsed(task.duration_ms)}</Text>}
        {task.result_preview && !failed ? <Markdown text={task.result_preview} /> : null}
        {task.reports?.map((report, index) => (
          <Markdown key={index} text={report} />
        ))}
        {task.output_ref && (
          <Text className={BODY}>
            {`${taskOutput(task.output_ref)}${WORD_SEPARATOR}`}
            <Text style={MONO} className="text-muted-foreground">{task.output_ref.id}</Text>
          </Text>
        )}
      </Details>
    </View>
  )
}

export function TasksBody({ value }: BodyProps<OutputOf<"Tasks">>) {
  if (value.length === 0) return <Text className={BODY}>{NO_TASKS}</Text>
  return <Entries entries={value}>{(task) => <TaskCardView key={task.invocation_id} task={task} />}</Entries>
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
