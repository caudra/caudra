import { useContext, useState } from "react"
import { Text, TextInput, View } from "react-native"

import { AUTOMATION_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE, WORKFLOW_FEATURE } from "@/acp/controls"
import { brief } from "@/chat/budget"
import { itemsOf } from "@/chat/reducer"
import { offersActions } from "@/chat/row-actions"
import { panelTitle, todosOf } from "@/chat/todos/model"
import type { ChatSession, MessageItem } from "@/chat/types"
import { SESSION_CONTROLS, UNDO_REVERT_LABEL } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { LIST_FEATURE, TASKS_LABEL } from "@/orchestration/model"
import { sessionLabel, type ListedSession } from "@/sessions/api"
import { RENAME_SESSION, SAVE_LABEL, SESSION_RENAMED, SESSION_TITLE_LABEL } from "@/sessions/rename"
import { chatOpenFor, controlsOf, sessionFeatures, StoreContext, useApp } from "@/store"
import { requestedIn } from "@/watch/requested"
import { BottomSheet, SaidLine, SheetButton, SheetTitle } from "~/asks/controls"
import { RetryWait } from "~/chat/activity"
import type { ChatSheet } from "~/chat/sheets"
import { SESSION_NOTIFICATIONS, useSilence } from "~/push/session-notifications"
import { icons } from "~/ui/icons"
import { useKeepAwakeAction } from "~/ui/keep-awake"
import { ListRow } from "~/ui/list-row"
import { ChatActions } from "~/workbench/chat-actions"

export const PROMPTS_LABEL = "Prompts"
/** How many of the latest prompts the sheet lists. */
const LISTED_PROMPTS = 10
const BACKGROUND_FEATURES = [LIST_FEATURE, WORKFLOW_FEATURE, AUTOMATION_FEATURE]

/** The session's prompts that take actions in a session that lists `features`, latest first. */
function prompts(session: ChatSession, features: readonly string[]): MessageItem[] {
  return session.turns.order
    .flatMap((id) => {
      const key = session.turns.byId[id].prompt
      const item = key === null ? undefined : session.entities[key]
      return item?.type === "message" && offersActions(item, features) ? [item] : []
    })
    .reverse()
    .slice(0, LISTED_PROMPTS)
}

/** The session's name, editable, from the listing `listed` it had when it opened. */
function Rename({ listed }: { listed: ListedSession }) {
  const store = useContext(StoreContext)!
  const shown = useApp((state) => state.sessions[listed.id]?.title)
  const [title, setTitle] = useState(() => sessionLabel(listed, shown))
  const { said, pending, run } = useControl()
  const text = title.trim()
  const save = () =>
    void run(async () => {
      await store.getState().changeSession(listed, { title: text }, SESSION_RENAMED)
      return null
    })
  return (
    <View className="gap-2">
      <View className="flex-row items-center gap-2">
        <TextInput
          autoFocus
          testID="rename-input"
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={SESSION_TITLE_LABEL}
          value={title}
          editable={!pending}
          onChangeText={setTitle}
          onSubmitEditing={() => text && save()}
          className="min-h-11 flex-1 rounded-md border border-border px-3 py-2 text-base text-foreground"
        />
        <SheetButton testID="rename-save" icon={icons.rename} label={SAVE_LABEL} disabled={pending || !text} onPress={save} />
      </View>
      <SaidLine said={said} />
    </View>
  )
}

/** The session's own controls on a phone: its changes, receipt and shell, its
 * name, its notifications, its todo list, its background work, full screen,
 * its latest prompts to edit, retry, fork or revert to, and the undo of a
 * revert. Each but the notifications and full screen shows only where the
 * session offers it. */
export function SessionControlsSheet({
  sessionId,
  open,
  onClose,
  onFullScreen,
}: {
  sessionId: string
  open: (sheet: ChatSheet) => void
  onClose: () => void
  onFullScreen: () => void
}) {
  const store = useContext(StoreContext)!
  const session = useApp((state) => state.sessions[sessionId])
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const pendingRevert = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const listing = useApp((state) => state.known[sessionId])
  const silence = useSilence(sessionId)
  const { said, pending, run } = useControl()
  const [renaming, setRenaming] = useState(false)
  const keepAwake = useKeepAwakeAction("chat")
  if (session === undefined) return null
  const has = (feature: string) => features.includes(feature)
  const todos = todosOf(session, null)
  const listed = prompts(session, features)
  const undo = has(UNREVERT_FEATURE) && (!has(REVERT_AT_FEATURE) || pendingRevert)
  const hasTasks = BACKGROUND_FEATURES.some(has) || requestedIn(itemsOf(session)).ids.length > 0
  return (
    <BottomSheet testID="controls-sheet" visible onClose={onClose} header={<SheetTitle icon={icons.controls}>{SESSION_CONTROLS}</SheetTitle>}
      footer={(undo || said) && <>
        {undo && <SheetButton testID="undo-revert" icon={icons.retry} label={UNDO_REVERT_LABEL} disabled={!ready || pending} onPress={() => void run(() => store.getState().unrevert(sessionId))} />}
        <SaidLine said={said} />
      </>}>
      <ChatActions sessionId={sessionId} onClose={onClose} />
      {listing !== undefined && <>
        <ListRow testID="open-rename" icon={icons.rename} title={RENAME_SESSION} onPress={() => setRenaming(!renaming)} />
        {renaming && <Rename key={listing.id} listed={listing} />}
      </>}
      <RetryWait sessionId={sessionId} />
      <ListRow testID="open-notifications" icon={silence === null ? icons.notifications : icons.mute} title={SESSION_NOTIFICATIONS} meta={silence ?? undefined} chevron onPress={() => open({ kind: "notifications" })} />
      {todos.length > 0 && <ListRow testID="open-todos" icon={icons.todos} title={panelTitle(todos, null)} chevron onPress={() => open({ kind: "todos" })} />}
      {hasTasks && <ListRow testID="open-background" icon={icons.background} title={TASKS_LABEL} chevron onPress={() => open({ kind: "background" })} />}
      <ListRow
        testID="chat-full-screen"
        icon={icons.fullScreen}
        title={FULL_SCREEN}
        onPress={() => {
          onClose()
          onFullScreen()
        }}
      />
      <ListRow testID="chat-keep-awake" icon={keepAwake.icon} title={keepAwake.label} onPress={keepAwake.toggle} />
      {listed.length > 0 && (
        <View testID="controls-prompts" className="gap-1">
          <Text className="text-sm font-medium text-foreground">{PROMPTS_LABEL}</Text>
          {listed.map((item) => (
            <ListRow key={item.key} testID={`open-prompt-${item.key}`} icon={icons.edit} title={brief(item.text)} chevron onPress={() => open({ kind: "prompt", key: item.key })} />
          ))}
        </View>
      )}
    </BottomSheet>
  )
}
