import { useCallback, useEffect, useRef, useState, type ReactNode, type RefObject } from "react"
import { Pressable, Text, View, type ViewInstance } from "react-native"

import { HOOK_FEATURE, firingLine, firingList, hookState, unseenFailures, type HookFiring } from "@/acp/controls"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import type { Subagent } from "@/chat/types"
import {
  ARM_LABEL,
  HISTORY_LABEL,
  HOOK_RULE,
  HOOK_STATES,
  HOOKS_LABEL,
  HOOKS_PAUSED_TEXT,
  HOOKS_RESUMED_TEXT,
  DISARM_LABEL,
  NO_FIRINGS,
  NO_HOOKS,
  PAUSE_ALL_LABEL,
  RESUME_ALL_LABEL,
} from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { errorMessage } from "@/lib/error-message"
import {
  ACTIVE_STATES,
  elapsed,
  flattened,
  IN_BACKGROUND_FACT,
  lineage,
  LIST_FEATURE,
  LOADING_TASKS,
  NO_TASKS,
  READ_ONLY_TASKS,
  REFRESH_TASKS,
  stopTaskText,
  TASKS_LABEL,
  TRANSCRIPT_FEATURE,
  type Task,
} from "@/orchestration/model"
import { conversationOf, shellOfTask } from "@/orchestration/target"
import { useTaskList } from "@/orchestration/use-task-list"
import { chatOpenFor, controlsOf, sessionFeatures, useApp } from "@/store"
import { Buttons, ErrorText, SaidLine, SheetButton, SheetContent, SheetFrame, SheetTitle, type SheetScroll } from "~/asks/controls"
import type { BackgroundAt, ChatSheet } from "~/chat/sheets"
import { TaskState } from "~/chat/task-state"
import { RemoteCommissions } from "~/inbox/remote-commissions"
import { Icon, type IconProps } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"

const FACT_SEPARATOR = " · "
const INDENT_DP = 12
const MAX_DEPTH = 3
const FOLDED_LINES = 3
const NO_SUBAGENTS: readonly Subagent[] = []
const NO_TASK_ROWS: readonly Task[] = []

type Scroll = RefObject<SheetScroll | null>
type Reveal = { ref: RefObject<ViewInstance | null>; onLayout: () => void }

/** Scrolls `scroll` once to the view it is set on, the first time that lays out while `wanted`. */
function useReveal(scroll: Scroll, wanted: boolean): Reveal {
  const ref = useRef<ViewInstance>(null)
  const shown = useRef(false)
  const onLayout = () => {
    const inner = scroll.current?.getInnerViewRef()
    if (!wanted || shown.current || !inner || !ref.current) return
    shown.current = true
    scroll.current?.scrollTo({ y: ref.current.getBoundingClientRect().top - inner.getBoundingClientRect().top, animated: false })
  }
  return { ref, onLayout }
}

export function Section({ title, icon, reveal, children }: { title: string; icon: IconProps["icon"]; reveal?: Reveal; children: ReactNode }) {
  return (
    <View ref={reveal?.ref} onLayout={reveal?.onLayout} className="gap-2 border-t border-border pt-3" accessibilityLabel={title}>
      <View className="flex-row items-center gap-2">
        <Icon icon={icon} size="sm" className="text-muted-foreground" />
        <Text accessibilityRole="header" className="text-sm font-medium text-foreground">{title}</Text>
      </View>
      {children}
    </View>
  )
}

/** What a task said last: its latest report, else its result, folded to a few lines until tapped. */
function Latest({ task }: { task: Task }) {
  const [open, setOpen] = useState(false)
  const text = task.reports?.at(-1) ?? task.result_preview
  if (!text) return null
  return (
    <Pressable testID="task-latest" accessibilityRole="button" accessibilityState={{ expanded: open }} onPress={() => setOpen(!open)}>
      <Text selectable numberOfLines={open ? undefined : FOLDED_LINES} className="text-xs text-muted-foreground">{text}</Text>
    </Pressable>
  )
}

function TaskRow({ sessionId, task, tasks, depth, transcripts, ready, stopped, open, focused, scroll }: { sessionId: string; task: Task; tasks: readonly Task[]; depth: number; transcripts: boolean; ready: boolean; stopped: () => void; open: (sheet: ChatSheet) => void; focused: boolean; scroll: Scroll }) {
  const reveal = useReveal(scroll, focused)
  const stopChild = useApp((state) => state.stopChild)
  const child = useApp((state) => conversationOf(task, state.sessions[sessionId], transcripts))
  const subagents = useApp((state) => state.sessions[sessionId]?.subagents ?? NO_SUBAGENTS)
  const shell = shellOfTask(task, tasks, subagents)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const facts = [task.kind, elapsed(task), ...(task.background ? [IN_BACKGROUND_FACT] : [])].join(FACT_SEPARATOR)
  const stop = () => {
    setBusy(true)
    setError(null)
    stopChild(sessionId, task.task_id, task.kind === "shell" ? "task" : "subagent")
      .then(stopped)
      .catch((failure: unknown) => setError(errorMessage(failure)))
      .finally(() => setBusy(false))
  }
  return (
    <View ref={reveal.ref} onLayout={reveal.onLayout} testID="task-row" accessibilityState={{ selected: focused }} className={`gap-1 rounded-md border p-3 ${focused ? "border-primary" : "border-border"}`} style={{ marginLeft: Math.min(depth, MAX_DEPTH) * INDENT_DP }}>
      <View className="flex-row items-start gap-2">
        <Icon icon={task.kind === "shell" ? icons.shell : icons.subagent} size="sm" className="text-muted-foreground" />
        <Text className="min-w-0 flex-1 text-sm font-medium text-foreground">{task.label}</Text>
        <TaskState state={task.state} />
      </View>
      <Text className="text-xs text-muted-foreground">{facts}</Text>
      <Latest task={task} />
      <Buttons>
        {child !== null && <SheetButton testID="task-open" icon={icons.forward} label={OPEN_CONVERSATION} onPress={() => open({ kind: "child", subagentId: child, task })} />}
        {shell !== null && <SheetButton testID="task-open-output" icon={icons.openOutput} label={OPEN_OUTPUT} onPress={() => open({ kind: "shell", shell })} />}
        {ACTIVE_STATES.has(task.state) && (
          <SheetButton testID="task-stop" icon={icons.stop} label={stopTaskText(task, busy)} disabled={!ready || busy} onPress={stop} />
        )}
      </Buttons>
      <ErrorText text={error} />
    </View>
  )
}

function Tasks({ sessionId, ready, open, focus, scroll }: { sessionId: string; ready: boolean; open: (sheet: ChatSheet) => void; focus: string | null; scroll: Scroll }) {
  const transcripts = useApp((state) => sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE))
  const { list: data, error, refresh } = useTaskList(sessionId)
  const tasks = data?.tasks ?? NO_TASK_ROWS
  const rows = flattened(lineage(tasks))
  return (
    <View testID="tasks" className="gap-2">
      {!ready && <Text className="text-sm text-muted-foreground">{READ_ONLY_TASKS}</Text>}
      <ErrorText text={error} />
      {data === null && error === null && <Text className="text-sm text-muted-foreground">{LOADING_TASKS}</Text>}
      {data !== null && rows.length === 0 && <Text className="text-sm text-muted-foreground">{NO_TASKS}</Text>}
      {rows.map(({ node, depth }) => (
        <TaskRow
          key={node.task.invocation_id}
          sessionId={sessionId}
          task={node.task}
          tasks={tasks}
          depth={depth}
          transcripts={transcripts}
          ready={ready}
          stopped={refresh}
          open={open}
          focused={node.task.task_id === focus}
          scroll={scroll}
        />
      ))}
      <View className="flex-row">
        <IconButton testID="tasks-refresh" icon={icons.refresh} label={REFRESH_TASKS} chipLabel={REFRESH_TASKS} onPress={refresh} />
      </View>
    </View>
  )
}

/** The session's hooks to arm or disarm, each with its newest firings on request. Showing them
 * counts the failed firings heard so far as seen. */
function Hooks({ sessionId, ready, reveal }: { sessionId: string; ready: boolean; reveal: Reveal }) {
  const hookControl = useApp((state) => state.hookControl)
  const sawFailures = useApp((state) => state.sawHookFailures)
  const unseen = useApp((state) => unseenFailures(controlsOf(state, sessionId).hooks))
  const entries = useApp((state) => controlsOf(state, sessionId).hooks.entries) ?? []
  useEffect(() => {
    if (unseen > 0) sawFailures(sessionId)
  }, [unseen, sawFailures, sessionId])
  const [history, setHistory] = useState<{ name: string; firings: HookFiring[] } | null>(null)
  const { said, pending, run } = useControl()
  const list = useCallback(async () => {
    await hookControl(sessionId, { action: "list" })
    return null
  }, [hookControl, sessionId])
  useEffect(() => {
    if (ready) void run(list)
  }, [ready, run, list])
  const act = (request: Parameters<typeof hookControl>[1], done: string | null = null) =>
    void run(async () => {
      await hookControl(sessionId, request)
      await list()
      return done
    })
  const showHistory = (name: string) =>
    void run(async () => {
      setHistory({ name, firings: firingList(await hookControl(sessionId, { action: "history", name })) })
      return null
    })
  const disabled = !ready || pending
  return (
    <Section title={HOOKS_LABEL} icon={icons.hooks} reveal={reveal}>
      <Buttons>
        <SheetButton testID="hooks-pause" label={PAUSE_ALL_LABEL} disabled={disabled} onPress={() => act({ action: "pause" }, HOOKS_PAUSED_TEXT)} />
        <SheetButton testID="hooks-resume" label={RESUME_ALL_LABEL} disabled={disabled} onPress={() => act({ action: "resume" }, HOOKS_RESUMED_TEXT)} />
      </Buttons>
      <SaidLine said={said} />
      {entries.length === 0 && <Text className="text-xs text-muted-foreground">{NO_HOOKS} {HOOK_RULE}</Text>}
      {entries.map((entry) => {
        const { kind, reason } = hookState(entry)
        return (
        <View key={entry.name} testID="hook" className="gap-2 rounded-md border border-border p-3">
          <View className="flex-row items-center gap-2">
            <View className="min-w-0 flex-1">
              <Text numberOfLines={1} className="text-sm text-foreground">{entry.name}</Text>
              <Text numberOfLines={3} className="text-xs text-muted-foreground">{reason ?? entry.description}</Text>
            </View>
            <StatusPill testID={`hook-state-${entry.name}`} label={HOOK_STATES[kind].label} tone={HOOK_STATES[kind].tone} />
          </View>
          <Buttons>
            {entry.armed === null ? (
              <SheetButton testID={`hook-arm-${entry.name}`} label={ARM_LABEL} disabled={disabled} onPress={() => act({ action: "arm", name: entry.name })} />
            ) : (
              <SheetButton testID={`hook-disarm-${entry.name}`} label={DISARM_LABEL} disabled={disabled} onPress={() => act({ action: "disarm", name: entry.name })} />
            )}
            <SheetButton testID={`hook-history-${entry.name}`} label={HISTORY_LABEL} disabled={disabled} onPress={() => showHistory(entry.name)} />
          </Buttons>
          {history?.name === entry.name && (
            <View testID={`hook-firings-${entry.name}`} className="gap-0.5">
              {history.firings.length === 0 ? (
                <Text className="text-xs text-muted-foreground">{NO_FIRINGS}</Text>
              ) : (
                history.firings.map((firing) => <Text key={firing.fire_id} className="text-xs text-muted-foreground">{firingLine(firing)}</Text>)
              )}
            </View>
          )}
        </View>
        )
      })}
    </Section>
  )
}

/** The session's work that runs beside the conversation: its tasks and hooks.
 * Each part shows only where the session lists its feature. */
export function BackgroundSheet({ sessionId, at, open, onClose }: { sessionId: string; at?: BackgroundAt; open: (sheet: ChatSheet) => void; onClose: () => void }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const scroll = useRef<SheetScroll>(null)
  const hooks = useReveal(scroll, at?.kind === "hooks")
  return (
    <SheetFrame testID="background-sheet" visible onClose={onClose} header={<SheetTitle icon={icons.background}>{TASKS_LABEL}</SheetTitle>}>
      <SheetContent scrollRef={scroll}>
        {features.includes(LIST_FEATURE) && <Tasks sessionId={sessionId} ready={ready} open={open} focus={at?.kind === "task" ? at.taskId : null} scroll={scroll} />}
        <RemoteCommissions sessionId={sessionId} onClose={onClose} />
        {features.includes(HOOK_FEATURE) && <Hooks sessionId={sessionId} ready={ready} reveal={hooks} />}
      </SheetContent>
    </SheetFrame>
  )
}
