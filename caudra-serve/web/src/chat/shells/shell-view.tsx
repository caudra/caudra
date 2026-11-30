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
  OUTPUT_NOT_HERE,
  outputLabel,
  ownerText,
  SHELL_COMMAND_ACTIONS,
  sameHead,
  shellBoxRaw,
  shellBoxText,
  shellCall,
  shellHead,
  shellOutputText,
  shellRefusal,
  shellTitle,
  shownShell,
  STOP_COMMAND,
  STOP_FOREGROUND_KEEPS,
  type ShellHead,
} from "@/chat/shell-view"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import { ParentContext, useParent, useSubagent } from "#web/chat/children/source"
import { DeferredBody } from "#web/chat/deferred-output"
import { useFramed } from "#web/chat/framed"
import { ShowInChat } from "#web/chat/show-in-chat"
import { FullOutputAction, OutputBox, type BoxStatus } from "#web/chat/tools/output-box"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { SideView, type SideViewMode } from "#web/components/surfaces/side-view"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { SaidLine } from "#web/controls/parts"
import { copy } from "#web/lib/clipboard"
import { ModeMark } from "#web/orchestration/mode-mark"
import { OPEN_IN_TASKS } from "#web/orchestration/task-link"
import { offered } from "#web/orchestration/task-actions"
import { ActivityTrigger } from "#web/status/activity-chips"
import { useControl } from "@/headless/use-control"
import { sessionFeatures, useApp, type ShellTarget } from "@/store"

const TASKS_PANEL = "tasks"

function refusal(error: unknown): never {
  throw shellRefusal(error)
}

/** The ⋯ menu in a shell command's head: copying it and what it printed, the
 * way to its task, and, while it runs and the session lets this page, moving
 * it to the background and stopping it once the reader confirms. What an
 * action answered shows under the head. */
function ShellViewMenu({ sessionId, shell, head, running, ready }: { sessionId: string; shell: ShellTarget; head: ShellHead; running: boolean; ready: boolean }) {
  const router = useRouter({ warn: false })
  const parent = useContext(ParentContext)
  const control = useApp((state) => sessionFeatures(state, sessionId).includes(SHELL_CONTROL_FEATURE))
  const stopChild = useApp((state) => state.stopChild)
  const stopShell = useApp((state) => state.stopShell)
  const backgroundShell = useApp((state) => state.backgroundShell)
  const openShell = useApp((state) => state.openShell)
  const acted = useControl()
  const [confirming, setConfirming] = useState(false)
  const { taskId, command } = head
  const call = shellCall(shell)
  const foreground = running && ready && control && taskId === null && head.inTurn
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
    head.known ? { label: COPY_LABELS.copyOutput, icon: CopyIcon, onSelect: () => copy(shellOutputText(shownShell(parent?.get(), shell)), COPY_LABELS.copyOutput, true) } : null,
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

/** The box that fills the view with what `shell` printed, read at most once a
 * frame so only the box draws as it prints: what it prints while it runs,
 * then its result in the same box, or its task's report once it ran in the
 * background. Its status line tells the time, which the head's pill leaves
 * out. A result too large to send with its call leaves the box for the whole
 * of it, read from `pageSession`, once the reader asks. */
function ShellBox({ shell, head, pageSession }: { shell: ShellTarget; head: ShellHead; pageSession: string | null }) {
  const parent = useContext(ParentContext)
  const outputPage = useApp((state) => state.outputPage)
  const [released, setReleased] = useState(false)
  const services = useMemo<ChatServices>(
    () => (pageSession === null ? {} : { sessionId: pageSession, outputPage: (id, handle, offset) => outputPage(pageSession, id, handle, offset) }),
    [outputPage, pageSession]
  )
  const key = `${shell.callId}:${shell.lane}:${shell.taskId}`
  const text = useFramed(parent, (session) => shellBoxText(shownShell(session, shell)), key)
  const raw = useFramed(parent, (session) => shellBoxRaw(shownShell(session, shell)), key)
  const { deferred } = head
  if (released && deferred !== null) {
    return (
      <ServicesContext value={services}>
        <DeferredBody key={deferred.handle} id={shell.callId} deferred={deferred} />
      </ServicesContext>
    )
  }
  const running = isOpen(head.execution)
  const status: BoxStatus = running ? { running, label: null, since: head.startedAt } : { running, label: head.duration }
  return <OutputBox text={text} raw={raw} status={status} cap={null} action={deferred && <FullOutputAction onClick={() => setReleased(true)} />} />
}

/** What the command printed, or why the view cannot show it. */
function ShellOutput({ shell, head, streams, pageSession }: { shell: ShellTarget; head: ShellHead; streams: boolean; pageSession: string | null }) {
  if (!head.known) return <Note title={OUTPUT_NOT_HERE} />
  if (head.taskId !== null && isOpen(head.execution) && !streams) return <Note title={LIVE_OUTPUT_UNAVAILABLE}>{LIVE_OUTPUT_LATER}</Note>
  return (
    <div className="shell-view-body">
      <ShellBox shell={shell} head={head} pageSession={pageSession} />
    </div>
  )
}

/** What the shell command `shell` of `sessionId` prints, beside or over the
 * conversation: live while it runs, in its turn or as a background task, and
 * how it ended once it did. It stays open after the command ends. A command
 * moved to the background goes on showing here as its task. */
export function ShellView({ sessionId, shell, mode, ready, seat, actions }: { sessionId: string; shell: ShellTarget; mode: SideViewMode; ready: boolean; seat?: ReactNode; actions?: ReactNode }) {
  const head = useParent((session) => shellHead(shownShell(session, shell)), sameHead)
  const running = isOpen(head.execution)
  const title = shellTitle(head.command)
  const owner = useSubagent(shell.lane ?? "")
  const streams = useApp((state) => sessionFeatures(state, sessionId).includes(TASK_OUTPUT_FEATURE))
  const taskOutput = useApp((state) => state.taskOutput)
  const openChild = useApp((state) => state.openChild)
  const close = useCallback(() => openChild(sessionId, null), [openChild, sessionId])
  const { taskId } = head
  useEffect(() => {
    if (taskId !== null && streams) taskOutput(sessionId, { taskId }).catch(() => undefined)
  }, [taskOutput, sessionId, taskId, streams])
  const heading = (
    <>
      <StatusPill size="sm" tone={stateTone(head.execution)} live={running} label={head.label} data-testid="shell-state" />
      <ModeMark background={taskId !== null} />
      <ShowInChat sessionId={sessionId} target={{ kind: "shell", shell }} mode={mode} testId="shell-show-in-chat" />
      <ShellViewMenu sessionId={sessionId} shell={shell} head={head} running={running} ready={ready} />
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
      mono={head.command !== null}
      head={heading}
      marks={{ "data-testid": "shell-view", "data-call": shell.callId, "data-task": taskId ?? "", "data-running": running }}
    >
      <ShellOutput shell={shell} head={head} streams={streams} pageSession={shell.lane === null ? sessionId : (owner?.childSessionId ?? null)} />
      {seat !== undefined && <div className="child-bar">{seat}</div>}
    </SideView>
  )
}
