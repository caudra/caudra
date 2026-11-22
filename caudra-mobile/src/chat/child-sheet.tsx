import { useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState } from "react"
import { Modal, Pressable, ScrollView, Text, TextInput, View } from "react-native"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"
import { useShallow } from "zustand/react/shallow"

import { LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { MODEL_OPTION } from "@/acp/wire"
import { backgroundAnswerText, offersBackground } from "@/chat/children/background"
import { earlierThan } from "@/chat/children/reconcile"
import { childPath, listedChild } from "@/chat/children/session"
import { childAsking, childEnding, childStanding } from "@/chat/children/standing"
import {
  BACK_TO_MAIN,
  BACKGROUND_CHILD,
  BACKGROUND_FAILED,
  BACKGROUNDING_CHILD,
  GUIDANCE_QUEUED,
  MOVE_TO_COMPOSER,
  STOP_CHILD,
  STOP_KEEPS,
  STOPPING_CHILD,
  UNREAD_GUIDANCE,
} from "@/chat/children/words"
import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { joinedDrafts } from "@/composer/draft"
import { GUIDANCE_RETURNED_TEXT, GUIDANCE_TRAY_LABEL, RETURNED_SEPARATOR } from "@/composer/task-lanes"
import { CHOOSE_MODEL, optionChoices, RETRY_NOW_LABEL, RETRYING_NOW_TEXT, SWITCHED_TEXT } from "@/controls/model"
import { useControl, type Said } from "@/headless/use-control"
import { errorMessage } from "@/lib/error-message"
import {
  CONFIRM_REPLACE,
  DELIVERY_TEXT,
  GUIDE_FEATURE,
  GUIDE_FIELD,
  GUIDE_HINT,
  GUIDE_PLACEHOLDER,
  guidanceReason,
  guideTransition,
  KEEP_TURN,
  nextDelivery,
  REPLACE,
  REPLACE_CURRENT,
  REPLACEMENT_ACCEPTED,
  SEND_GUIDANCE,
  SENDING_GUIDANCE,
  type Delivery,
  type GuideTarget,
  type Task,
} from "@/orchestration/model"
import { pastRunOf } from "@/orchestration/target"
import { chatOpenFor, controlsOf, returnedOf, sessionFeatures, shownTaskQueue, StoreContext, taskWaiting, useApp, type AppState } from "@/store"
import { Buttons, ErrorText, OptionRow, SaidLine, SheetButton, SheetContent, SheetFrame, SheetTitle } from "~/asks/controls"
import { ChildFacts, ChildStrip, StandingPill } from "~/chat/child-details"
import { CallList, MessageList } from "~/chat/message-list"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { ComposerButton } from "~/composer/composer"
import { ActionMenu, type MenuAction } from "~/ui/action-menu"
import { confirmAction } from "~/ui/confirm-action"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const GUIDE_UNSUPPORTED = "Update the server to guide or replace subagent turns."
export const GUIDE_VENDOR = "This agent's subagents do not take guidance."
export const GUIDE_READ_ONLY = "This session is read-only here."
export const GUIDE_OFFLINE = "Reconnecting to the server."
export const CHILD_ACTIONS = "Subagent actions"
export const SEND_OPTIONS = "More ways to send"
export const CHILD_MODEL = "Model"
const CHILD_MODEL_DETAIL = "For this subagent's next request."
const FILL = { flex: 1 }
const NO_WAITING: readonly string[] = []
const NO_CALLS: readonly string[] = []
const NO_STEPS: readonly Subagent[] = []

/** The guidance `subagentId` has waiting: its task's list where the session keeps one, else what the session said it queued. */
function waitingOf(state: AppState, sessionId: string, subagent: Subagent | undefined): readonly string[] {
  if (subagent === undefined) return NO_WAITING
  const listed = shownTaskQueue(controlsOf(state, sessionId), subagent.id)
  if (listed) return listed.items.map((item) => item.summary)
  return subagent.queuedGuidance?.map((guidance) => guidance.text) ?? NO_WAITING
}

/** Guidance the child gave back unread, which the person can move to the session's message box. */
function UnreadGuidance({ sessionId, subagentId }: { sessionId: string; subagentId: string }) {
  const store = useContext(StoreContext)!
  const returned = useApp((state) => returnedOf(state, sessionId, subagentId))
  if (!returned?.length) return null
  const move = () => {
    const { takeReturnedGuidance, updateOutsideDraft } = store.getState()
    const text = takeReturnedGuidance(sessionId, subagentId)
    if (text !== null) updateOutsideDraft(sessionId, (draft) => joinedDrafts(draft, { text, attachments: [] }))
  }
  return (
    <View testID="unread-guidance" accessibilityRole="alert" className="gap-1 rounded-md border border-border p-3">
      <Text className="text-sm text-foreground">{UNREAD_GUIDANCE}</Text>
      <Text numberOfLines={4} className="text-sm text-muted-foreground">{returned.map((entry) => entry.text).join(RETURNED_SEPARATOR)}</Text>
      <Buttons>
        <SheetButton testID="move-to-composer" label={MOVE_TO_COMPOSER} onPress={move} />
      </Buttons>
    </View>
  )
}

/** The models a running child can switch to for its next request. */
function ChildModelSheet({ sessionId, taskId, ready, onClose }: { sessionId: string; taskId: string; ready: boolean; onClose: () => void }) {
  const options = useApp((state) => state.sessions[sessionId]?.configOptions)
  const choices = useMemo(() => optionChoices(options ?? [], MODEL_OPTION), [options])
  const liveSwitch = useApp((state) => state.liveSwitch)
  const { said, pending, run } = useControl()
  const [picked, setPicked] = useState<string | null>(null)
  const pick = (model: string) => {
    setPicked(model)
    void run(async () => {
      await liveSwitch(sessionId, { taskId, model })
      return SWITCHED_TEXT
    })
  }
  return (
    <SheetFrame testID="child-model" visible onClose={onClose} header={<SheetTitle icon={icons.model}>{CHOOSE_MODEL}</SheetTitle>}>
      <SheetContent footer={said && <SaidLine said={said} />}>
        <Text className="text-xs text-muted-foreground">{CHILD_MODEL_DETAIL}</Text>
        {choices.map((choice) => (
          <OptionRow key={choice.value} label={choice.name} picked={choice.value === picked} many={false} disabled={!ready || pending} onPress={() => pick(choice.value)} />
        ))}
      </SheetContent>
    </SheetFrame>
  )
}

/** What the header's menu offers for a child at work: moving it to the
 * background, ending its retry wait, switching its model, and stopping it
 * after a confirmation. `said` is what the last of them answered. */
function useChildActions(sessionId: string, subagent: Subagent | undefined, childSessionId: string, ready: boolean): { actions: MenuAction[]; said: Said; switching: boolean; endSwitch: () => void } {
  const store = useContext(StoreContext)!
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const canBackground = useApp((state) => subagent !== undefined && offersBackground(state, sessionId, subagent.id))
  const retrying = useApp((state) => controlsOf(state, childSessionId).runtime.retry !== null)
  const { said, pending, run } = useControl()
  const [switching, setSwitching] = useState(false)
  const endSwitch = useCallback(() => setSwitching(false), [])
  const actions: MenuAction[] = []
  if (subagent?.state !== "working") return { actions, said, switching: false, endSwitch }
  const { id } = subagent
  const stopping = subagent.stopping === true
  if (canBackground)
    actions.push({
      testID: "child-background",
      icon: icons.background,
      title: subagent.backgrounding ? BACKGROUNDING_CHILD : BACKGROUND_CHILD,
      disabled: subagent.backgrounding || pending,
      onPress: () =>
        void run(async () => {
          const answer = await store.getState().backgroundChild(sessionId, id).catch((cause: unknown) => {
            throw cause instanceof Error ? cause : new Error(BACKGROUND_FAILED)
          })
          return answer === null ? null : backgroundAnswerText(answer)
        }),
    })
  if (retrying && features.includes(RETRY_NOW_FEATURE))
    actions.push({
      testID: "child-retry",
      icon: icons.retry,
      title: RETRY_NOW_LABEL,
      disabled: !ready || pending,
      onPress: () =>
        void run(async () => {
          await store.getState().retryNow(sessionId, id)
          return RETRYING_NOW_TEXT
        }),
    })
  if (features.includes(LIVE_SWITCH_FEATURE)) actions.push({ testID: "child-model", icon: icons.model, title: CHILD_MODEL, disabled: !ready, onPress: () => setSwitching(true) })
  actions.push({
    testID: "child-stop",
    icon: icons.stop,
    title: stopping ? STOPPING_CHILD : STOP_CHILD,
    disabled: !ready || stopping || pending,
    onPress: () =>
      confirmAction(STOP_CHILD, STOP_KEEPS.subagent, STOP_CHILD, () =>
        void run(async () => {
          await store.getState().stopChild(sessionId, id, "subagent")
          return null
        })
      ),
  })
  return { actions, said, switching, endSwitch }
}

/** Why the child takes no guidance now, or null where it does. */
function guideBlock(state: AppState, sessionId: string, subagent: Subagent | undefined, past: boolean, ready: boolean): string | null {
  const working = !past && subagent?.state === "working"
  const target: GuideTarget = { task_id: subagent?.id ?? "", kind: "agent", state: !working ? "completed" : subagent.stopping ? "cancelling" : "running" }
  const ended = guidanceReason(target)
  if (ended !== null) return ended
  if (!sessionFeatures(state, sessionId).includes(GUIDE_FEATURE)) return GUIDE_UNSUPPORTED
  if (state.sessions[sessionId]?.childTier === "vendor") return GUIDE_VENDOR
  if (!chatOpenFor(state, sessionId)) return GUIDE_OFFLINE
  return ready ? null : GUIDE_READ_ONLY
}

/** The message box docked under a child's conversation: Send guidance, and
 * Replace behind a confirmation in its menu. It stays in place while the
 * child takes no guidance, and says why. It says whether what was sent
 * waits for the child or the child took it. */
function ChildGuide({ sessionId, subagentId, subagent, past, ready, waiting }: { sessionId: string; subagentId: string; subagent: Subagent | undefined; past: boolean; ready: boolean; waiting: number }) {
  const store = useContext(StoreContext)!
  const reason = useApp((state) => guideBlock(state, sessionId, subagent, past, ready))
  const returned = useApp((state) => returnedOf(state, sessionId, subagentId))
  const ended = useApp((state) => controlsOf(state, sessionId).endedTasks[subagentId] === true)
  const [text, setText] = useState("")
  const [restored, setRestored] = useState(false)
  const [guide, dispatch] = useReducer(guideTransition, { kind: "editing" })
  const [delivery, setDelivery] = useState<Delivery | null>(null)
  const [options, setOptions] = useState(false)
  const submitting = useRef(false)
  const unavailable = reason !== null
  const busy = guide.kind === "sending"
  const sendable = !unavailable && !busy && text.trim() !== ""

  useEffect(() => setDelivery((was) => was && nextDelivery(was, waiting)), [waiting])
  useEffect(() => {
    if (!returned?.length || ended || unavailable) return
    const back = store.getState().takeReturnedGuidance(sessionId, subagentId)
    if (back === null) return
    setText((current) => (current.trim() ? `${current}${RETURNED_SEPARATOR}${back}` : back))
    setRestored(true)
  }, [returned, ended, unavailable, store, sessionId, subagentId])

  async function send(interrupt: boolean) {
    if (submitting.current || unavailable) return
    submitting.current = true
    try {
      const result = await store.getState().guideTask(sessionId, subagentId, text, interrupt)
      dispatch({ type: "sent", guidance: result.guidance })
      setDelivery(result.guidance === "queued" ? nextDelivery("sent", waiting) : null)
      setText("")
      setRestored(false)
    } catch (error) {
      dispatch({ type: "failed", error: errorMessage(error) })
    } finally {
      submitting.current = false
    }
  }

  function submit(interrupt: boolean) {
    const event = { type: "submit" as const, text, interrupt }
    const next = guideTransition(guide, event)
    dispatch(event)
    if (next.kind === "sending") void send(interrupt)
  }

  return (
    <View testID="child-composer" className="gap-2 border-t border-border bg-background px-3 py-2">
      {guide.kind === "confirming" && (
        <View accessibilityLabel={REPLACE_CURRENT} className="gap-2 rounded-md border border-destructive p-3">
          <Text className="text-sm text-foreground">{CONFIRM_REPLACE}</Text>
          <Buttons>
            <SheetButton testID="guide-replace-confirm" tone="destructive" label={REPLACE_CURRENT} disabled={unavailable} onPress={() => {
              dispatch({ type: "confirm" })
              void send(true)
            }} />
            <SheetButton label={KEEP_TURN} onPress={() => dispatch({ type: "cancel" })} />
          </Buttons>
        </View>
      )}
      <TextInput
        testID="guide-input"
        placeholderTextColorClassName="accent-muted-foreground"
        accessibilityLabel={GUIDE_FIELD}
        placeholder={GUIDE_PLACEHOLDER}
        multiline
        editable={!unavailable && !busy && guide.kind !== "confirming"}
        value={text}
        onChangeText={(value) => {
          setText(value)
          setRestored(false)
          dispatch({ type: "edit" })
        }}
        className={`max-h-32 min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground ${unavailable ? "opacity-50" : ""}`}
      />
      <View className="flex-row items-center gap-1">
        <Text testID="guide-reason" numberOfLines={2} className="min-w-0 flex-1 text-xs text-muted-foreground">{reason}</Text>
        <IconButton testID="guide-send-menu" icon={icons.down} label={SEND_OPTIONS} disabled={!sendable || guide.kind === "confirming"} onPress={() => setOptions(true)} />
        <ComposerButton testID="guide-send" tone="primary" icon={icons.guide} label={busy ? SENDING_GUIDANCE : SEND_GUIDANCE} hint={GUIDE_HINT}
          disabled={!sendable || guide.kind === "confirming"} onPress={() => submit(false)} />
      </View>
      {options && <ActionMenu title={GUIDE_FIELD} testID="guide-send-options" visible onClose={() => setOptions(false)}
        actions={[{ testID: "guide-replace", icon: icons.retry, title: REPLACE, onPress: () => submit(true) }]} />}
      {restored && <Text accessibilityLiveRegion="polite" testID="guidance-returned" className="text-sm text-foreground">{GUIDANCE_RETURNED_TEXT}</Text>}
      {guide.kind === "editing" && <ErrorText text={guide.error} />}
      {guide.kind === "sent" && (
        <Text testID="guide-status" accessibilityLiveRegion="polite" className="text-sm text-foreground">
          {guide.guidance === "queued" ? DELIVERY_TEXT[delivery ?? "sent"] : REPLACEMENT_ACCEPTED}
        </Text>
      )}
    </View>
  )
}

/** `initial` as the session's task list names it now, read again each time
 * the session's tasks change: its newest run, or the same run where it is a past one. */
function useListedTask(sessionId: string, initial: Task | undefined, past: boolean): Task | undefined {
  const listTasks = useApp((state) => state.listTasks)
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const [task, setTask] = useState(initial)
  const taskId = initial?.task_id
  useEffect(() => {
    if (taskId === undefined || revision === 0) return
    let current = true
    listTasks(sessionId)
      .then((list) => current && setTask((was) => list.tasks.find((listed) => listed.task_id === taskId && (!past || listed.invocation_id === was?.invocation_id)) ?? was))
      .catch(() => undefined)
    return () => {
      current = false
    }
  }, [listTasks, sessionId, taskId, revision, past])
  return initial && task
}

/** The conversation of the child `subagentId` over the whole screen, or the
 * calls its parent's transcript holds of a child with no conversation of its
 * own, with what it said last, the guidance waiting for it, and the message
 * box that guides it. Its header names how it stands and, while it runs,
 * offers its actions in a menu. Scrolling to the top reads earlier pages. For a
 * child the session drew no row for, as one in the background, the header
 * reads its listed `task`. Back closes it. */
export function ChildSheet({ sessionId, subagentId, task, ready, onClose }: { sessionId: string; subagentId: string; task?: Task; ready: boolean; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const insets = useSafeAreaInsets()
  const openSheet = useContext(OpenSheet)
  const row = useApp((state) => state.sessions[sessionId]?.subagents.find((child) => child.id === subagentId))
  const run = useMemo(() => task && pastRunOf(task, subagentId), [task, subagentId])
  const listedTask = useListedTask(sessionId, row === undefined ? task : undefined, run !== undefined)
  const subagent = useMemo(() => row ?? (listedTask && listedChild(listedTask)), [row, listedTask])
  const ancestors = useApp(useShallow((state) => {
    const session = state.sessions[sessionId]
    return session === undefined ? NO_STEPS : childPath(session, subagentId).slice(0, -1)
  }))
  const asking = useApp((state) => childAsking(state.sessions[sessionId], subagentId))
  const listed = useApp((state) => taskWaiting(state, sessionId, subagentId))
  const waiting = useApp(useShallow((state) => waitingOf(state, sessionId, subagent)))
  const earlier = useApp((state) => {
    const conversation = state.sessions[sessionId]?.childConversations[subagentId]
    return conversation === undefined ? null : earlierThan(conversation)
  })
  const loadingEarlier = useApp((state) => state.sessions[sessionId]?.childConversations[subagentId]?.history.reading?.earlier === true)
  const readEarlier = useCallback(() => {
    if (!loadingEarlier) store.getState().readEarlier(sessionId, subagentId)
  }, [store, sessionId, subagentId, loadingEarlier])
  const source = useMemo<TranscriptSource>(
    () => ({ subscribe: store.subscribe, get: () => store.getState().sessions[sessionId]?.childConversations[subagentId]?.shown ?? EMPTY_TRANSCRIPT }),
    [store, sessionId, subagentId]
  )
  const projected = useApp((state) => state.sessions[sessionId]?.children[subagentId] ?? NO_CALLS)
  const conversationEmpty = useApp((state) => !state.sessions[sessionId]?.childConversations[subagentId]?.shown.turns.order.length)
  const projectedOnly = conversationEmpty && projected.length > 0
  const childSessionId = subagent?.childSessionId ?? `${sessionId}/${subagentId}`
  const callSessionId = projectedOnly ? sessionId : childSessionId
  const scope = useMemo<RowScope>(() => ({ sessionId, callSessionId, nested: true }), [sessionId, callSessionId])
  const { actions, said, switching, endSwitch } = useChildActions(sessionId, run === undefined ? subagent : undefined, childSessionId, ready)
  const [menu, setMenu] = useState(false)
  useEffect(() => {
    store.getState().openChild(sessionId, subagentId, run)
    return () => store.getState().openChild(sessionId, null)
  }, [store, sessionId, subagentId, run])
  const standing = childStanding(subagent, asking, listed)
  const ending = subagent && childEnding(subagent)
  const working = subagent?.state === "working"
  const label = subagent?.label || subagentId
  return (
    <Modal visible animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <KeyboardAvoidingView behavior="padding" style={FILL}>
        <View testID="child-sheet" className="flex-1 bg-background" style={{ paddingTop: insets.top, paddingBottom: insets.bottom }}>
          <View className="flex-1 gap-2 px-3">
            <View className="flex-row items-center">
              <ScrollView horizontal showsHorizontalScrollIndicator={false} className="shrink grow-0" contentContainerClassName="items-center gap-1">
                <IconButton testID="back-to-main" icon={icons.previous} label={BACK_TO_MAIN} chipLabel={BACK_TO_MAIN} onPress={onClose} />
                {ancestors.map((step) => (
                  <View key={step.id} className="flex-row items-center gap-1">
                    <Icon icon={icons.forward} size="sm" className="text-muted-foreground" />
                    <Pressable testID={`child-step-${step.id}`} accessibilityRole="button" onPress={() => openSheet({ kind: "child", subagentId: step.id })} className="min-h-11 max-w-48 justify-center px-2 active:bg-accent">
                      <Text numberOfLines={1} className="text-sm text-foreground">{step.label || step.id}</Text>
                    </Pressable>
                  </View>
                ))}
              </ScrollView>
              <View className="flex-1" />
              {actions.length > 0 && <IconButton testID="child-menu" icon={icons.more} label={CHILD_ACTIONS} onPress={() => setMenu(true)} />}
            </View>
            <View className="min-w-0 gap-1 px-1">
              <View className="flex-row flex-wrap items-center gap-2">
                <Text accessibilityRole="header" numberOfLines={1} className="shrink text-base font-semibold text-foreground">{label}</Text>
                <StandingPill testID="child-state" standing={standing} />
              </View>
              {subagent && <ChildFacts sessionId={sessionId} subagent={subagent} />}
              <SaidLine said={said} />
            </View>
            <RowScopeContext value={scope}>
              <RowServices rootSessionId={sessionId} sessionId={callSessionId}>
                {projectedOnly ? <CallList sessionId={sessionId} keys={projected} /> : (
                  <MessageList sessionId={sessionId} running={working} source={source} footers onStartReached={earlier === null ? undefined : readEarlier} loadingEarlier={loadingEarlier} />
                )}
              </RowServices>
            </RowScopeContext>
            {ending && !working && (
              <ScrollView className="max-h-40 grow-0 rounded-md bg-muted p-2">
                <Text className="text-xs font-medium text-foreground">{ending.title}</Text>
                {ending.text !== null && <Text selectable className="text-sm text-foreground">{ending.text}</Text>}
                <ErrorText text={ending.error} />
              </ScrollView>
            )}
            {waiting.length > 0 && (
              <View testID="child-waiting" className="gap-1">
                <Text className="text-xs font-medium text-muted-foreground">{`${GUIDANCE_TRAY_LABEL} · ${waiting.length}`}</Text>
                {waiting.map((text, index) => (
                  <Text key={index} numberOfLines={2} accessibilityLabel={`${GUIDANCE_QUEUED}: ${text}`} className="rounded-md border border-dashed border-border px-2 py-1 text-sm text-foreground">{text}</Text>
                ))}
              </View>
            )}
            <UnreadGuidance sessionId={sessionId} subagentId={subagentId} />
            <ChildStrip key={subagentId} sessionId={sessionId} subagentId={subagentId} label={label} working={working} />
          </View>
          <ChildGuide sessionId={sessionId} subagentId={subagentId} subagent={subagent} past={run !== undefined} ready={ready} waiting={waiting.length} />
        </View>
      </KeyboardAvoidingView>
      {menu && <ActionMenu title={label} testID="child-actions" visible onClose={() => setMenu(false)} actions={actions} />}
      {switching && subagent && <ChildModelSheet sessionId={sessionId} taskId={subagent.id} ready={ready} onClose={endSwitch} />}
    </Modal>
  )
}
