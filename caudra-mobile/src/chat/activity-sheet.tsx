import { Pressable, Text, View } from "react-native"

import { NEEDS_ANSWER } from "@/chat/children/words"
import { ownerText, shellTitle } from "@/chat/shell-view"
import { HOOKS_LABEL, needsApprovalText } from "@/controls/model"
import { type Activity, type RunningAgent, type RunningShell } from "@/orchestration/activity"
import type { TaskList } from "@/orchestration/model"
import { useActivity } from "@/orchestration/use-activity"
import { useApp } from "@/store"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Section } from "~/chat/background-sheet"
import { Clock } from "~/chat/clock"
import { ModeMark } from "~/chat/mode-mark"
import type { ChatSheet } from "~/chat/sheets"
import { TaskState } from "~/chat/task-state"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { StatusPill } from "~/ui/status-pill"

export const ACTIVITY = "Activity"
export const RUNNING_AGENTS = "Running subagents"
export const SHELLS = "Shells"
export const WAITING_FOR_YOU = "Subagents waiting for you"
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
 * list it was read from, which the store holds for every view. */
export function useSessionActivity(sessionId: string): { activity: Activity; list: TaskList | null } {
  const activity = useActivity(sessionId)
  const list = useApp((state) => state.taskLists[sessionId] ?? null)
  return { activity, list }
}

function running(activity: Activity): number {
  return activity.agents.count + activity.shells.count
}

/** One chip beside the activity line, where anything runs or waits beside the
 * conversation: how many run, else Activity, with what waits for an answer
 * and the failed hook firings not yet seen. It opens the activity sheet. */
export function ActivityChip({ sessionId, open }: { sessionId: string; open: (sheet: ChatSheet) => void }) {
  const { activity } = useSessionActivity(sessionId)
  const count = running(activity)
  const waiting = activity.waiting.length
  const failed = activity.hooks.unseenFailures
  const stopped = activity.hooks.needsApproval
  if (count === 0 && waiting === 0 && failed === 0 && stopped === 0 && !activity.hooks.armed) return null
  const label = count > 0 ? runningText(count) : ACTIVITY
  const badges = [
    ...(waiting > 0 ? [waitingText(waiting)] : []),
    ...(stopped > 0 ? [needsApprovalText(stopped)] : []),
    ...(failed > 0 ? [failedText(failed)] : []),
  ]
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
      {stopped > 0 && <StatusPill testID="activity-hooks-stopped" label={needsApprovalText(stopped)} tone="warn" />}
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
        {agent.background !== null && <ModeMark background={agent.background} />}
        {agent.startedAt !== null && <Clock since={agent.startedAt} testID="activity-agent-clock" />}
      </>}
      meta={agent.activity ?? undefined}
      chevron
      onPress={() => open({ kind: "child", subagentId: agent.open, task })}
    />
  )
}

function ShellRow({ shell, open }: { shell: RunningShell; open: (sheet: ChatSheet) => void }) {
  const target = { callId: shell.callId, lane: shell.subagentId, ...(shell.taskId !== null && { taskId: shell.taskId }) }
  return (
    <ListRow
      testID="activity-shell"
      icon={icons.shell}
      title={shellTitle(shell.command ?? shell.label)}
      pills={<>
        <TaskState state={shell.state} />
        <ModeMark background={shell.background} />
        {shell.startedAt !== null && <Clock since={shell.startedAt} testID="activity-shell-clock" />}
      </>}
      meta={shell.owner === null ? undefined : ownerText(shell.owner)}
      chevron
      onPress={() => open({ kind: "shell", shell: target })}
    />
  )
}

/** What runs and waits beside the conversation of `sessionId`, a group each:
 * running agents, which open their conversation; shells, which open what they print;
 * the subagents waiting for an answer, which open the one asking; and the
 * hooks, which open where Tasks lists them. */
export function ActivitySheet({ sessionId, open, onClose }: { sessionId: string; open: (sheet: ChatSheet) => void; onClose: () => void }) {
  const { activity, list } = useSessionActivity(sessionId)
  const { agents, shells, waiting, hooks } = activity
  const armed = hooks.armed ?? 0
  const showsHooks = armed > 0 || hooks.needsApproval > 0 || hooks.unseenFailures > 0
  const empty = agents.count === 0 && shells.count === 0 && waiting.length === 0 && !showsHooks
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
          {shells.rows.map((shell) => (
            <ShellRow key={`${shell.subagentId ?? ""}:${shell.callId}`} shell={shell} open={open} />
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
      {showsHooks && (
        <View className="border-t border-border pt-3">
          <ListRow
            testID="activity-hooks"
            icon={icons.hooks}
            title={HOOKS_LABEL}
            meta={armed > 0 ? armedText(armed) : undefined}
            pills={
              <>
                {hooks.needsApproval > 0 && <StatusPill testID="activity-hooks-approval" label={needsApprovalText(hooks.needsApproval)} tone="warn" />}
                {hooks.unseenFailures > 0 && <StatusPill label={failedText(hooks.unseenFailures)} tone="error" />}
              </>
            }
            chevron
            onPress={() => open({ kind: "background", at: { kind: "hooks" } })}
          />
        </View>
      )}
    </BottomSheet>
  )
}
