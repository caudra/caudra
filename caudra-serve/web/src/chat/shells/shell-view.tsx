import { useRouter } from "@tanstack/react-router"
import { ArrowDownToLineIcon, CopyIcon, ListTreeIcon, SquareIcon, SquareTerminalIcon } from "lucide-react"
import { useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react"

import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import { TASK_OUTPUT_FEATURE } from "@/acp/tasks"
import { isOpen } from "@/chat/calls"
import { BACKGROUND_CHILD, STOP_KEEPS } from "@/chat/children/words"
import { COPY_LABELS } from "@/chat/row-actions"
import {
  CLOSE_OUTPUT,
  LIVE_OUTPUT_LATER,
  LIVE_OUTPUT_UNAVAILABLE,
  OPENS_SHELL,
  nestedTail,
  OUTPUT_NOT_HERE,
  outputLabel,
  SHELL_COMMAND_ACTIONS,
  sameShell,
  shellCall,
  shellCommand,
  shellOutputText,
  shellRefusal,
  shellStanding,
  shownShell,
  STOP_COMMAND,
  STOP_FOREGROUND_KEEPS,
  type ShownShell,
} from "@/chat/shell-view"
import { ServicesContext, TranscriptContext, useSessionTranscript, type ChatServices } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { Clock } from "#web/chat/clock-leaf"
import { childTranscript, ParentContext, projectedTranscript, useParent, useSubagent } from "#web/chat/children/source"
import { ShowInChat } from "#web/chat/show-in-chat"
import { CallBody } from "#web/chat/tools/bodies/call"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { TailWindow } from "#web/chat/tools/window"
import { parsedOutput } from "@/chat/tools/nested"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { SideView, type SideViewMode } from "#web/components/surfaces/side-view"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { SaidLine } from "#web/controls/parts"
import { copy } from "#web/lib/clipboard"
import { ModeMark } from "#web/orchestration/mode-mark"
import { OPEN_IN_TASKS } from "#web/orchestration/task-link"
import { offered } from "#web/orchestration/task-actions"
import { ActivityTrigger, ownerText, SHELL_COMMAND } from "#web/status/activity-chips"
import { useControl } from "@/headless/use-control"
import { sessionFeatures, useApp, type ShellTarget } from "@/store"

const META = "shrink-0 text-xs text-muted-foreground tabular-nums"
const TASKS_PANEL = "tasks"
/** Where the output of a command a batch or snippet ran keeps what its reader opened. */
const OUTPUT_SCOPE = "shell-view"

function refusal(error: unknown): never {
  throw shellRefusal(error)
}

/** The ⋯ menu in a shell command's head: copying it and what it printed, the
 * way to its task, and, while it runs and the session lets this page, moving
 * it to the background and stopping it once the reader confirms. What an
 * action answered shows under the head. */
function ShellViewMenu({ sessionId, shell, shown, running, ready }: { sessionId: string; shell: ShellTarget; shown: ShownShell; running: boolean; ready: boolean }) {
  const router = useRouter({ warn: false })
  const control = useApp((state) => sessionFeatures(state, sessionId).includes(SHELL_CONTROL_FEATURE))
  const stopChild = useApp((state) => state.stopChild)
  const stopShell = useApp((state) => state.stopShell)
  const backgroundShell = useApp((state) => state.backgroundShell)
  const openShell = useApp((state) => state.openShell)
  const acted = useControl()
  const [confirming, setConfirming] = useState(false)
  const { taskId } = shown
  const command = shellCommand(shown)
  const output = shellOutputText(shown)
  const call = shellCall(shell)
  const foreground = running && ready && control && taskId === null && shown.item !== null
  const stoppable = running && ready && (taskId !== null || foreground)
  const moveToBackground = () =>
    void acted.run(async () => {
      const moved = await backgroundShell(sessionId, call).catch(refusal)
      openShell(sessionId, { ...shell, taskId: moved })
      return null
    })
  const stop = () =>
    void acted.run(async () => {
      await (taskId === null ? stopShell(sessionId, call).catch(refusal) : stopChild(sessionId, taskId, "task"))
      return null
    })
  const actions = offered(
    command === null ? null : { label: COPY_LABELS.copyCommand, icon: CopyIcon, onSelect: () => copy(command, COPY_LABELS.copyCommand) },
    output === "" ? null : { label: COPY_LABELS.copyOutput, icon: CopyIcon, onSelect: () => copy(output, COPY_LABELS.copyOutput, true) },
    taskId === null || !router
      ? null
      : {
          label: OPEN_IN_TASKS,
          icon: ListTreeIcon,
          onSelect: () => void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search: { panel: TASKS_PANEL, task: taskId }, state: { openTask: true } }),
        },
    foreground ? { label: BACKGROUND_CHILD, icon: ArrowDownToLineIcon, disabled: acted.pending, onSelect: moveToBackground, testId: "shell-to-background" } : null,
    stoppable ? { label: STOP_COMMAND, icon: SquareIcon, destructive: true, disabled: acted.pending, movesFocus: true, onSelect: () => setConfirming(true), testId: "stop-shell" } : null
  )
  return (
    <>
      {actions.length > 0 && <RowMenu label={SHELL_COMMAND_ACTIONS} actions={actions} testId="shell-view-menu" />}
      <ConfirmAction
        open={confirming}
        onOpenChange={setConfirming}
        title={`${STOP_COMMAND}?`}
        detail={taskId === null ? STOP_FOREGROUND_KEEPS : STOP_KEEPS.task}
        confirm={STOP_COMMAND}
        onConfirm={stop}
        testId="confirm-stop-shell"
      />
      <div className="child-said empty:hidden">
        <SaidLine said={acted.said} />
      </div>
    </>
  )
}

function Note({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="child-shown" role="status" data-testid="shell-note">
      <p className="font-medium">{title}</p>
      {children && <p>{children}</p>}
    </div>
  )
}

/** What the command printed: as it prints while it runs, the call's own
 * result once it ended in its turn, and its task's report once it ended in the background. */
function ShellOutput({ shown, running, streams }: { shown: ShownShell; running: boolean; streams: boolean }) {
  const { item, nested, taskId, live, report } = shown
  if (taskId === null && item === null && nested === null) return <Note title={OUTPUT_NOT_HERE} />
  if (taskId !== null && running && !streams) return <Note title={LIVE_OUTPUT_UNAVAILABLE}>{LIVE_OUTPUT_LATER}</Note>
  const settled = taskId === null && !running
  const ranOutput = settled && nested !== null ? parsedOutput(nested.output) : null
  return (
    <div className="shell-view-body">
      {settled && item !== null ? (
        <CallBody item={item} tier="card" />
      ) : ranOutput !== null ? (
        <OutputBody output={ranOutput} scope={OUTPUT_SCOPE} input={nested?.input} />
      ) : (
        <TailWindow tail={(taskId === null ? (item?.call.tail ?? nestedTail(shown)) : running ? live?.tail : report?.output) ?? ""} live={running} empty fill />
      )}
    </div>
  )
}

/** The rows around the call that started `shell`, so its result reads its
 * conversation's pages, decisions and services as its card there does. */
function useOwningRows(sessionId: string, shell: ShellTarget, owner: Subagent | undefined, childRows: boolean) {
  const parent = useContext(ParentContext)!
  const root = useSessionTranscript(sessionId)
  const outputPage = useApp((state) => state.outputPage)
  const rowsSessionId = childRows ? (owner?.childSessionId ?? `${sessionId}/${shell.lane}`) : sessionId
  const transcript = useMemo(
    () => (shell.lane === null ? root : (childRows ? childTranscript : projectedTranscript)(parent, shell.lane)),
    [shell.lane, root, childRows, parent]
  )
  const services = useMemo<ChatServices>(
    () => ({
      sessionId: rowsSessionId,
      rootSessionId: sessionId,
      childConversation: shell.lane !== null,
      ...(shell.lane !== null && { lane: shell.lane }),
      outputPage: (id, handle, offset) => outputPage(rowsSessionId, id, handle, offset),
    }),
    [rowsSessionId, sessionId, shell.lane, outputPage]
  )
  return { transcript, services }
}

/** What the shell command `shell` of `sessionId` prints, beside or over the
 * conversation: live while it runs, in its turn or as a background task, and
 * how it ended once it did. It stays open after the command ends. A command
 * moved to the background goes on showing here as its task. */
export function ShellView({ sessionId, shell, mode, ready, seat, actions }: { sessionId: string; shell: ShellTarget; mode: SideViewMode; ready: boolean; seat?: ReactNode; actions?: ReactNode }) {
  const shown = useParent((session) => shownShell(session, shell), sameShell)
  const standing = shellStanding(shown)
  const running = isOpen(standing.execution)
  const command = shellCommand(shown)
  const title = command?.split("\n", 1)[0].trim() || SHELL_COMMAND
  const owner = useSubagent(shell.lane ?? "")
  const streams = useApp((state) => sessionFeatures(state, sessionId).includes(TASK_OUTPUT_FEATURE))
  const taskOutput = useApp((state) => state.taskOutput)
  const openChild = useApp((state) => state.openChild)
  const close = useCallback(() => openChild(sessionId, null), [openChild, sessionId])
  const { transcript, services } = useOwningRows(sessionId, shell, owner, shown.childRows)
  const { taskId } = shown
  const startedAt = shown.item?.call.startedAt
  useEffect(() => {
    if (taskId !== null && streams) taskOutput(sessionId, { taskId }).catch(() => undefined)
  }, [taskOutput, sessionId, taskId, streams])
  const head = (
    <>
      <StatusPill size="sm" tone={stateTone(standing.execution)} live={running} label={standing.label} data-testid="shell-state" />
      <ModeMark background={taskId !== null} />
      {running && startedAt !== undefined && <Clock since={startedAt} className={META} />}
      <ShowInChat sessionId={sessionId} target={{ kind: "shell", shell }} mode={mode} testId="shell-show-in-chat" />
      <ShellViewMenu sessionId={sessionId} shell={shell} shown={shown} running={running} ready={ready} />
      {actions}
      <div className="child-meta">
        {owner && <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{ownerText(owner.label || owner.id)}</span>}
        {mode !== "split" && <ActivityTrigger sessionId={sessionId} />}
      </div>
    </>
  )
  return (
    <SideView
      mode={mode}
      close={close}
      closeLabel={CLOSE_OUTPUT}
      openers={`[${OPENS_SHELL}="${CSS.escape(shell.callId)}"]`}
      label={outputLabel(title)}
      icon={SquareTerminalIcon}
      title={title}
      mono={command !== null}
      head={head}
      marks={{ "data-testid": "shell-view", "data-call": shell.callId, "data-task": taskId ?? "", "data-running": running }}
    >
      <TranscriptContext value={transcript}>
        <ServicesContext value={services}>
          <ShellOutput shown={shown} running={running} streams={streams} />
        </ServicesContext>
      </TranscriptContext>
      {seat !== undefined && <div className="child-bar">{seat}</div>}
    </SideView>
  )
}
