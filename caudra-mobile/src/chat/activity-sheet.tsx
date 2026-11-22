import { useEffect, useMemo } from "react"
import { Pressable, Text, View } from "react-native"

import { AUTOMATION_FEATURE } from "@/acp/controls"
import { NEEDS_ANSWER } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import type { ChatSession } from "@/chat/types"
import { AUTOMATIONS_LABEL } from "@/controls/model"
import { activityOf, type Activity, type RunningAgent, type RunningShell } from "@/orchestration/activity"
import type { TaskList } from "@/orchestration/model"
import { chatOpenFor, sessionFeatures, useApp } from "@/store"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Section } from "~/chat/background-sheet"
import { Clock } from "~/chat/clock"
import type { ChatSheet } from "~/chat/sheets"
import { useTaskList } from "~/chat/task-list"
import { TaskState } from "~/chat/task-state"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { StatusPill } from "~/ui/status-pill"

export const ACTIVITY = "Activity"
export const RUNNING_AGENTS = "Running agents"
export const SHELLS = "Shells"
export const WAITING_FOR_YOU = "Waiting for you"
export const SHELL_COMMAND = "Shell command"
export const NOTHING_RUNS = "Nothing runs or waits for you now."
const SHOW_ACTIVITY = "Shows what runs and waits beside this conversation."
const LABEL_SEPARATOR = ", "
const CHIP_HIT_SLOP = 6

export function runningText(count: number): string {
  return `${count} running`
}

export function waitingText(count: number): string {
  return `${count} waiting`
}

export function failedText(count: number): string {
  return `${count} failed`
}

export function armedText(count: number): string {
  return `${count} armed`
}

export function moreText(count: number): string {
  return `${count} more`
}

/** What runs and waits beside the conversation of `sessionId`, with the task
 * list it was read with. Where the session runs automations, it lists them
 * once to count those armed. */
export function useSessionActivity(sessionId: string): { activity: Activity; list: TaskList | null } {
  const { list } = useTaskList(sessionId)
  const status = useApp((state) => (Object.hasOwn(state.statuses, sessionId) ? state.statuses[sessionId] : undefined))
  const session = useApp((state) => state.sessions[sessionId])
  const controls = useApp((state) => state.sessionControls[sessionId])
  const automationControl = useApp((state) => state.automationControl)
  const automations = useApp((state) => sessionFeatures(state, sessionId).includes(AUTOMATION_FEATURE) && chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  useEffect(() => {
    if (automations) automationControl(sessionId, { action: "list" }).catch(() => undefined)
  }, [automations, automationControl, sessionId])
  const activity = useMemo(() => activityOf({
    statuses: status === undefined ? {} : { [sessionId]: status },
    sessions: session === undefined ? {} : { [sessionId]: session },
    sessionControls: controls === undefined ? {} : { [sessionId]: controls },
  }, sessionId, list), [status, session, controls, sessionId, list])
  return { activity, list }
}

function running(activity: Activity): number {
  return activity.agents.count + activity.shells.count
}

/** One chip beside the activity line, where anything runs or waits beside the
 * conversation: how many run, else Activity, with what waits for an answer
 * and the failed automation firings not yet seen. It opens the activity sheet. */
export function ActivityChip({ sessionId, open }: { sessionId: string; open: (sheet: ChatSheet) => void }) {
  const { activity } = useSessionActivity(sessionId)
  const count = running(activity)
  const waiting = activity.waiting.length
  const failed = activity.automations.unseenFailures
  if (count === 0 && waiting === 0 && failed === 0 && !activity.automations.armed) return null
  const label = count > 0 ? runningText(count) : ACTIVITY
  const badges = [...(waiting > 0 ? [waitingText(waiting)] : []), ...(failed > 0 ? [failedText(failed)] : [])]
  return (
    <Pressable
      testID="activity-chip"
      accessibilityRole="button"
      accessibilityLabel={[label, ...badges].join(LABEL_SEPARATOR)}
      accessibilityHint={SHOW_ACTIVITY}
      hitSlop={CHIP_HIT_SLOP}
      onPress={() => open({ kind: "activity" })}
      className="min-h-8 flex-row items-center gap-1.5 rounded-full border border-border px-3 active:bg-accent"
    >
      {count > 0 ? <View className="size-2 rounded-full bg-emerald-500" /> : <Icon icon={icons.background} size="sm" className="text-muted-foreground" />}
      <Text className="text-xs font-medium text-foreground">{label}</Text>
      {waiting > 0 && <StatusPill testID="activity-waiting" label={waitingText(waiting)} tone="warn" />}
      {failed > 0 && <StatusPill testID="activity-failed" label={failedText(failed)} tone="error" />}
    </Pressable>
  )
}

function More({ count, shown }: { count: number; shown: number }) {
  if (count <= shown) return null
  return <Text testID="activity-more" className="text-xs text-muted-foreground">{moreText(count - shown)}</Text>
}

function AgentRow({ agent, task, open }: { agent: RunningAgent; task: TaskList["tasks"][number] | undefined; open: (sheet: ChatSheet) => void }) {
  return (
    <ListRow
      testID="activity-agent"
      icon={icons.subagent}
      title={agent.label}
      pills={<>
        <TaskState state={agent.state} />
        {agent.startedAt !== null && <Clock since={agent.startedAt} testID="activity-agent-clock" />}
      </>}
      meta={agent.activity ?? undefined}
      chevron
      onPress={() => open({ kind: "child", subagentId: agent.open, task })}
    />
  )
}

/** The label of a running shell: its task's, else its call's title, as the conversation that ran it holds it. */
function shellLabel(session: ChatSession | undefined, shell: RunningShell): string {
  if (shell.label !== null) return shell.label
  const call = shell.callId === null ? undefined : session?.entities[toolKey(shell.callId)]
  return call?.type === "tool" && call.call.title ? call.call.title : SHELL_COMMAND
}

function shellTarget(shell: RunningShell): ChatSheet {
  if (shell.taskId !== null) return { kind: "background", at: { kind: "task", taskId: shell.taskId } }
  if (shell.subagentId !== null) return { kind: "child", subagentId: shell.subagentId }
  return { kind: "background" }
}

/** What runs and waits beside the conversation of `sessionId`, a group each:
 * running agents, which open their conversation; shells, which open in Tasks;
 * the subagents waiting for an answer, which open the one asking; and the
 * automations, which open where Tasks lists them. */
export function ActivitySheet({ sessionId, open, onClose }: { sessionId: string; open: (sheet: ChatSheet) => void; onClose: () => void }) {
  const { activity, list } = useSessionActivity(sessionId)
  const session = useApp((state) => state.sessions[sessionId])
  const { agents, shells, waiting, automations } = activity
  const armed = automations.armed ?? 0
  const showsAutomations = armed > 0 || automations.unseenFailures > 0
  const empty = agents.count === 0 && shells.count === 0 && waiting.length === 0 && !showsAutomations
  return (
    <BottomSheet testID="activity-sheet" visible onClose={onClose} header={<SheetTitle icon={icons.background}>{ACTIVITY}</SheetTitle>}>
      {empty && <Text className="text-sm text-muted-foreground">{NOTHING_RUNS}</Text>}
      {agents.count > 0 && (
        <Section title={RUNNING_AGENTS} icon={icons.subagent}>
          {agents.rows.map((agent) => (
            <AgentRow key={agent.taskId} agent={agent} task={list?.tasks.find((task) => task.task_id === agent.taskId)} open={open} />
          ))}
          <More count={agents.count} shown={agents.rows.length} />
        </Section>
      )}
      {shells.count > 0 && (
        <Section title={SHELLS} icon={icons.shell}>
          {shells.rows.map((shell, index) => (
            <ListRow key={shell.taskId ?? shell.callId ?? index} testID="activity-shell" icon={icons.shell} title={shellLabel(session, shell)} chevron onPress={() => open(shellTarget(shell))} />
          ))}
          <More count={shells.count} shown={shells.rows.length} />
        </Section>
      )}
      {waiting.length > 0 && (
        <Section title={WAITING_FOR_YOU} icon={icons.question}>
          {waiting.map((child) => (
            <ListRow key={child.subagentId} testID="activity-waiting-child" icon={icons.subagent} title={child.label} pills={<StatusPill label={NEEDS_ANSWER} tone="warn" />} chevron
              onPress={() => open({ kind: "child", subagentId: child.subagentId })} />
          ))}
        </Section>
      )}
      {showsAutomations && (
        <View className="border-t border-border pt-3">
          <ListRow
            testID="activity-automations"
            icon={icons.automation}
            title={AUTOMATIONS_LABEL}
            meta={armed > 0 ? armedText(armed) : undefined}
            pills={automations.unseenFailures > 0 && <StatusPill label={failedText(automations.unseenFailures)} tone="error" />}
            chevron
            onPress={() => open({ kind: "background", at: { kind: "automations" } })}
          />
        </View>
      )}
    </BottomSheet>
  )
}
