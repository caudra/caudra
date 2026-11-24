import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { Modal, ScrollView, Text, View, type NativeScrollEvent, type ScrollViewInstance } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import { TASK_OUTPUT_FEATURE } from "@/acp/tasks"
import { isOpen } from "@/chat/calls"
import { BACK_TO_MAIN, BACKGROUND_CHILD, STOP_KEEPS } from "@/chat/children/words"
import { AT_END_PX } from "@/chat/follow"
import { COPY_LABELS } from "@/chat/row-actions"
import {
  LIVE_OUTPUT_LATER,
  LIVE_OUTPUT_UNAVAILABLE,
  nestedTail,
  OUTPUT_NOT_HERE,
  ownerText,
  sameShell,
  SHELL_COMMAND_ACTIONS,
  shellCall,
  shellCommand,
  shellOutputText,
  shellRefusal,
  shellStanding,
  shellTitle,
  shownShell,
  STOP_COMMAND,
  STOP_FOREGROUND_KEEPS,
  type ShownShell,
} from "@/chat/shell-view"
import { parsedOutput } from "@/chat/tools/nested"
import { TranscriptContext, useSessionTranscript } from "@/chat/transcript"
import { useControl } from "@/headless/use-control"
import { stateTone } from "@/lib/state-tone"
import { sessionFeatures, StoreContext, useApp, type ShellTarget } from "@/store"
import { SaidLine } from "~/asks/controls"
import { useChildTranscript } from "~/chat/child-sheet"
import { Clock } from "~/chat/clock"
import { ModeMark } from "~/chat/mode-mark"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { ShowInChatButton } from "~/chat/show-in-chat"
import { NO_OUTPUT_YET, ToolBody } from "~/chat/tools/body"
import { OutputView } from "~/chat/tools/output"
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

function atEnd({ contentOffset, contentSize, layoutMeasurement }: NativeScrollEvent): boolean {
  return contentSize.height - layoutMeasurement.height - contentOffset.y <= AT_END_PX
}

/** What the command printed so far, kept at its end while it runs unless the reader scrolled away from it. */
function Tail({ text, live }: { text: string; live: boolean }) {
  const scroll = useRef<ScrollViewInstance>(null)
  const following = useRef(true)
  return (
    <ScrollView
      ref={scroll}
      testID="shell-output"
      className="flex-1 rounded-md bg-muted"
      contentContainerClassName="p-2"
      onContentSizeChange={() => {
        if (live && following.current) scroll.current?.scrollToEnd({ animated: false })
      }}
      onScroll={({ nativeEvent }) => {
        following.current = atEnd(nativeEvent)
      }}
      scrollEventThrottle={16}
    >
      <Text selectable style={MONO} className="text-xs text-foreground">{text === "" ? NO_OUTPUT_YET : text}</Text>
    </ScrollView>
  )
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
function OwningRows({ sessionId, shell, childRows, children }: { sessionId: string; shell: ShellTarget; childRows: boolean; children: ReactNode }) {
  const lane = shell.lane ?? ""
  const root = useSessionTranscript(sessionId)
  const child = useChildTranscript(sessionId, lane)
  const childSessionId = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === lane)?.childSessionId)
  const callSessionId = childRows ? (childSessionId ?? `${sessionId}/${lane}`) : sessionId
  const scope = useMemo<RowScope>(
    () => ({ sessionId, callSessionId, nested: shell.lane !== null, ...(shell.lane !== null && { lane: shell.lane }) }),
    [sessionId, callSessionId, shell.lane]
  )
  return (
    <TranscriptContext value={childRows ? child : root}>
      <RowScopeContext value={scope}>
        <RowServices rootSessionId={sessionId} sessionId={callSessionId}>
          <ScrollView className="flex-1" contentContainerClassName="gap-2 pb-3">{children}</ScrollView>
        </RowServices>
      </RowScopeContext>
    </TranscriptContext>
  )
}

/** What the command printed: as it prints while it runs, in its turn or as a background task, the call's own
 * result once it ended in its turn, and its task's report once it ended in the background. */
function ShellOutput({ sessionId, shell, shown, running, streams }: { sessionId: string; shell: ShellTarget; shown: ShownShell; running: boolean; streams: boolean }) {
  const { item, nested, taskId, live, report } = shown
  if (taskId === null && item === null && nested === null) return <Note title={OUTPUT_NOT_HERE} />
  if (taskId !== null && running && !streams) return <Note title={LIVE_OUTPUT_UNAVAILABLE} detail={LIVE_OUTPUT_LATER} />
  const settled = taskId === null && !running
  const ranOutput = settled && nested !== null ? parsedOutput(nested.output) : null
  const rows = { sessionId, shell, childRows: shown.childRows }
  if (settled && item !== null) return <OwningRows {...rows}><ToolBody item={item} /></OwningRows>
  if (ranOutput !== null) return <OwningRows {...rows}><OutputView output={ranOutput} depth={0} input={nested?.input} /></OwningRows>
  return <Tail text={(taskId === null ? (item?.call.tail ?? nestedTail(shown)) : running ? live?.tail : report?.output) ?? ""} live={running} />
}

/** The ⋯ menu of a shell command: copying it and what it printed, the way to its task, and, while it runs and the
 * session takes it, moving it to the background and stopping it once the reader confirms. */
function useShellActions(sessionId: string, shell: ShellTarget, shown: ShownShell, running: boolean, ready: boolean) {
  const store = useContext(StoreContext)!
  const open = useContext(OpenSheet)
  const control = useApp((state) => sessionFeatures(state, sessionId).includes(SHELL_CONTROL_FEATURE))
  const { said, pending, run } = useControl()
  const { taskId } = shown
  const command = shellCommand(shown)
  const output = shellOutputText(shown)
  const call = shellCall(shell)
  const foreground = running && ready && control && taskId === null && shown.item !== null
  const actions: MenuAction[] = []
  if (command !== null) actions.push({ testID: "shell-copy-command", icon: icons.copy, title: COPY_LABELS.copyCommand, onPress: () => void copyText(command) })
  if (output !== "") actions.push({ testID: "shell-copy-output", icon: icons.copy, title: COPY_LABELS.copyOutput, onPress: () => void copyText(output) })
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
 * command, how it stands, whether it holds its turn and how long it has run,
 * with Show in chat and a menu of its actions. Back closes it. */
export function ShellSheet({ sessionId, shell, ready, onClose }: { sessionId: string; shell: ShellTarget; ready: boolean; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const insets = useSafeAreaInsets()
  const shown = useSession(sessionId, (session) => shownShell(session, shell), sameShell)
  const standing = shellStanding(shown)
  const running = isOpen(standing.execution)
  const command = shellCommand(shown)
  const title = shellTitle(command)
  const owner = useApp((state) => (shell.lane === null ? undefined : state.sessions[sessionId]?.subagents.find((row) => row.id === shell.lane)))
  const streams = useApp((state) => sessionFeatures(state, sessionId).includes(TASK_OUTPUT_FEATURE))
  const { actions, said } = useShellActions(sessionId, shell, shown, running, ready)
  const [menu, setMenu] = useState(false)
  const { taskId } = shown
  const startedAt = shown.item?.call.startedAt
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
            <StatusPill testID="shell-state" label={standing.label} tone={stateTone(standing.execution)} live={running} />
            <ModeMark background={taskId !== null} />
            {running && startedAt !== undefined && <Clock since={startedAt} testID="shell-clock" />}
            {owner && <Text numberOfLines={1} className="min-w-0 shrink text-xs text-muted-foreground">{ownerText(owner.label || owner.id)}</Text>}
          </View>
          <SaidLine said={said} />
        </View>
        <ShellOutput sessionId={sessionId} shell={shell} shown={shown} running={running} streams={streams} />
      </View>
      {menu && <ActionMenu title={title} testID="shell-actions" visible onClose={() => setMenu(false)} actions={actions} />}
    </Modal>
  )
}
