import { useContext, useEffect, useMemo, useState, type ReactNode } from "react"
import { Modal, ScrollView, Text, View } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import { TASK_OUTPUT_FEATURE } from "@/acp/tasks"
import { isOpen } from "@/chat/calls"
import { BACK_TO_MAIN, BACKGROUND_CHILD, STOP_KEEPS } from "@/chat/children/words"
import { COPY_LABELS } from "@/chat/row-actions"
import {
  LIVE_OUTPUT_LATER,
  LIVE_OUTPUT_UNAVAILABLE,
  OUTPUT_NOT_HERE,
  ownerText,
  sameHead,
  SHELL_COMMAND_ACTIONS,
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
import { TranscriptContext, useSessionTranscript } from "@/chat/transcript"
import { useControl } from "@/headless/use-control"
import { stateTone } from "@/lib/state-tone"
import { sessionFeatures, StoreContext, useApp, type ShellTarget } from "@/store"
import { SaidLine } from "~/asks/controls"
import { useChildTranscript } from "~/chat/child-sheet"
import { useFramed } from "@/chat/framed"
import { ModeMark } from "~/chat/mode-mark"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { ShowInChatButton } from "~/chat/show-in-chat"
import { DeferredBody } from "~/chat/tools/deferred"
import { FullOutputAction, OutputBox, useSessionSource, type BoxStatus } from "~/chat/tools/output-box"
import { OPEN_IN_TASKS } from "~/chat/tools/task"
import { useSession } from "~/chat/use-session"
import { MONO } from "~/markdown/fonts"
import { ActionMenu, type MenuAction } from "~/ui/action-menu"
import { copyText } from "~/ui/clipboard"
import { confirmAction } from "~/ui/confirm-action"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"

function refusal(error: unknown): never {
  throw shellRefusal(error)
}

function Note({ title, detail }: { title: string; detail?: string }) {
  return (
    <View testID="shell-note" accessibilityLiveRegion="polite" className="gap-1 rounded-md bg-muted p-3">
      <Text className="text-sm font-medium text-foreground">{title}</Text>
      {detail && <Text className="text-sm text-muted-foreground">{detail}</Text>}
    </View>
  )
}

/** The rows of the conversation that ran `shell` around its result, so it reads that conversation's pages and
 * services as its row there does. */
function OwningRows({ sessionId, shell, children }: { sessionId: string; shell: ShellTarget; children: ReactNode }) {
  const lane = shell.lane ?? ""
  const root = useSessionTranscript(sessionId)
  const child = useChildTranscript(sessionId, lane)
  const childSessionId = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === lane)?.childSessionId)
  const callSessionId = shell.lane === null ? sessionId : (childSessionId ?? `${sessionId}/${lane}`)
  const scope = useMemo<RowScope>(
    () => ({ sessionId, callSessionId, nested: shell.lane !== null, ...(shell.lane !== null && { lane: shell.lane }) }),
    [sessionId, callSessionId, shell.lane]
  )
  return (
    <TranscriptContext value={shell.lane === null ? root : child}>
      <RowScopeContext value={scope}>
        <RowServices rootSessionId={sessionId} sessionId={callSessionId}>
          <ScrollView className="flex-1" contentContainerClassName="gap-2 pb-3">{children}</ScrollView>
        </RowServices>
      </RowScopeContext>
    </TranscriptContext>
  )
}

/** The box that fills the sheet with what `shell` printed, read at most once a frame so only the box draws as it
 * prints: what it prints while it runs, then its result in the same box, or its task's report once it ran in the
 * background. Its status line tells the time. A result too large to send with its call leaves the box for the whole
 * of it once the reader asks. */
function ShellBox({ sessionId, shell, head }: { sessionId: string; shell: ShellTarget; head: ShellHead }) {
  const source = useSessionSource(sessionId)
  const [released, setReleased] = useState(false)
  const key = `${shell.callId}:${shell.lane}:${shell.taskId}`
  const text = useFramed(source, (session) => shellBoxText(shownShell(session, shell)), key)
  const raw = useFramed(source, (session) => shellBoxRaw(shownShell(session, shell)), key)
  const { deferred } = head
  if (released && deferred !== null) {
    return (
      <OwningRows sessionId={sessionId} shell={shell}>
        <DeferredBody key={deferred.handle} id={shell.callId} deferred={deferred} />
      </OwningRows>
    )
  }
  const running = isOpen(head.execution)
  const status: BoxStatus = running ? { running, label: null, since: head.startedAt } : { running, label: head.duration }
  return <OutputBox text={text} raw={raw} status={status} cap={null} action={deferred && <FullOutputAction onPress={() => setReleased(true)} />} />
}

/** What the command printed, or why the sheet cannot show it. */
function ShellOutput({ sessionId, shell, head, streams }: { sessionId: string; shell: ShellTarget; head: ShellHead; streams: boolean }) {
  if (!head.known) return <Note title={OUTPUT_NOT_HERE} />
  if (head.taskId !== null && isOpen(head.execution) && !streams) return <Note title={LIVE_OUTPUT_UNAVAILABLE} detail={LIVE_OUTPUT_LATER} />
  return <ShellBox sessionId={sessionId} shell={shell} head={head} />
}

/** The ⋯ menu of a shell command: copying it and what it printed, the way to its task, and, while it runs and the
 * session takes it, moving it to the background and stopping it once the reader confirms. */
function useShellActions(sessionId: string, shell: ShellTarget, head: ShellHead, running: boolean, ready: boolean) {
  const store = useContext(StoreContext)!
  const open = useContext(OpenSheet)
  const control = useApp((state) => sessionFeatures(state, sessionId).includes(SHELL_CONTROL_FEATURE))
  const { said, pending, run } = useControl()
  const { taskId, command } = head
  const call = shellCall(shell)
  const foreground = running && ready && control && taskId === null && head.inTurn
  const actions: MenuAction[] = []
  if (command !== null) actions.push({ testID: "shell-copy-command", icon: icons.copy, title: COPY_LABELS.copyCommand, onPress: () => void copyText(command) })
  if (head.known) {
    const output = () => shellOutputText(shownShell(store.getState().sessions[sessionId], shell))
    actions.push({ testID: "shell-copy-output", icon: icons.copy, title: COPY_LABELS.copyOutput, onPress: () => void copyText(output()) })
  }
  if (taskId !== null) actions.push({ testID: "shell-open-in-tasks", icon: icons.background, title: OPEN_IN_TASKS, onPress: () => open({ kind: "background", at: { kind: "task", taskId } }) })
  if (foreground)
    actions.push({
      testID: "shell-to-background",
      icon: icons.toBackground,
      title: BACKGROUND_CHILD,
      disabled: pending,
      onPress: () =>
        void run(async () => {
          const moved = await store.getState().backgroundShell(sessionId, call).catch(refusal)
          open({ kind: "shell", shell: { ...shell, taskId: moved } })
          return null
        }),
    })
  if (running && ready && (taskId !== null || foreground))
    actions.push({
      testID: "stop-shell",
      icon: icons.stop,
      title: STOP_COMMAND,
      disabled: pending,
      onPress: () =>
        confirmAction(STOP_COMMAND, taskId === null ? STOP_FOREGROUND_KEEPS : STOP_KEEPS.task, STOP_COMMAND, () =>
          void run(async () => {
            await (taskId === null ? store.getState().stopShell(sessionId, call).catch(refusal) : store.getState().stopChild(sessionId, taskId, "task"))
            return null
          })
        ),
    })
  return { actions, said }
}

/** What the shell command `shell` of `sessionId` prints, over the whole
 * screen: live while it runs, in its turn or as a background task, and how it
 * ended once it did. It stays open after the command ends, and a command moved
 * to the background goes on showing here as its task. Its header names the
 * command, how it stands and whether it holds its turn, with Show in chat and
 * a menu of its actions, and the box's status line how long it has run. Back
 * closes it. */
export function ShellSheet({ sessionId, shell, ready, onClose }: { sessionId: string; shell: ShellTarget; ready: boolean; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const insets = useSafeAreaInsets()
  const head = useSession(sessionId, (session) => shellHead(shownShell(session, shell)), sameHead)
  const running = isOpen(head.execution)
  const { command, taskId } = head
  const title = shellTitle(command)
  const owner = useApp((state) => (shell.lane === null ? undefined : state.sessions[sessionId]?.subagents.find((row) => row.id === shell.lane)))
  const streams = useApp((state) => sessionFeatures(state, sessionId).includes(TASK_OUTPUT_FEATURE))
  const { actions, said } = useShellActions(sessionId, shell, head, running, ready)
  const [menu, setMenu] = useState(false)
  useEffect(() => {
    store.getState().openShell(sessionId, shell)
    return () => store.getState().openChild(sessionId, null)
  }, [store, sessionId, shell])
  useEffect(() => {
    if (taskId !== null && streams) store.getState().taskOutput(sessionId, { taskId }).catch(() => undefined)
  }, [store, sessionId, taskId, streams])
  return (
    <Modal visible animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <View testID="shell-sheet" className="flex-1 gap-2 bg-background px-3" style={{ paddingTop: insets.top, paddingBottom: insets.bottom }}>
        <View className="flex-row items-center">
          <IconButton testID="back-to-main" icon={icons.previous} label={BACK_TO_MAIN} chipLabel={BACK_TO_MAIN} onPress={onClose} />
          <View className="flex-1" />
          <ShowInChatButton sessionId={sessionId} target={{ kind: "shell", shell }} testID="shell-show-in-chat" />
          {actions.length > 0 && <IconButton testID="shell-view-menu" icon={icons.more} label={SHELL_COMMAND_ACTIONS} onPress={() => setMenu(true)} />}
        </View>
        <View className="min-w-0 gap-1 px-1">
          <View className="flex-row items-center gap-2">
            <Icon icon={icons.shell} size="sm" className="text-muted-foreground" />
            <Text accessibilityRole="header" numberOfLines={2} style={command === null ? undefined : MONO} className="shrink text-base font-semibold text-foreground">{title}</Text>
          </View>
          <View className="flex-row flex-wrap items-center gap-2">
            <StatusPill testID="shell-state" label={head.label} tone={stateTone(head.execution)} live={running} />
            <ModeMark background={taskId !== null} />
            {owner && <Text numberOfLines={1} className="min-w-0 shrink text-xs text-muted-foreground">{ownerText(owner.label || owner.id)}</Text>}
          </View>
          <SaidLine said={said} />
        </View>
        <ShellOutput sessionId={sessionId} shell={shell} head={head} streams={streams} />
      </View>
      {menu && <ActionMenu title={title} testID="shell-actions" visible onClose={() => setMenu(false)} actions={actions} />}
    </Modal>
  )
}
