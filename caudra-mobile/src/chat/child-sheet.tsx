import { useContext, useEffect, useMemo, useReducer, useRef, useState } from "react"
import { Modal, Pressable, ScrollView, Text, TextInput, View } from "react-native"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"
import { useShallow } from "zustand/react/shallow"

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
  LOAD_EARLIER,
  LOADING_EARLIER,
  MOVE_TO_COMPOSER,
  STOP_CHILD,
  STOPPING_CHILD,
  TASK_CONTROLS,
  UNREAD_GUIDANCE,
} from "@/chat/children/words"
import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { joinedDrafts } from "@/composer/draft"
import { GUIDANCE_RETURNED_TEXT, GUIDANCE_TRAY_LABEL, RETURNED_SEPARATOR } from "@/composer/task-lanes"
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
import { controlsOf, returnedOf, sessionFeatures, shownTaskQueue, StoreContext, taskWaiting, useApp, type AppState } from "@/store"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { ChildFacts, ChildStrip } from "~/chat/child-details"
import { CallList, MessageList } from "~/chat/message-list"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { FoldMark } from "~/chat/tools/line"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const GUIDE_UNSUPPORTED = "Update the server to guide or replace subagent turns."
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

/** Guidance for a running child, with the rarer Replace, behind a
 * confirmation, Move to background and Stop under More controls. It says
 * whether what was sent waits for the child or the child took it. */
function ChildGuide({ sessionId, subagent, ready, waiting }: { sessionId: string; subagent: Subagent; ready: boolean; waiting: number }) {
  const store = useContext(StoreContext)!
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(GUIDE_FEATURE))
  const canBackground = useApp((state) => offersBackground(state, sessionId, subagent.id))
  const returned = useApp((state) => returnedOf(state, sessionId, subagent.id))
  const ended = useApp((state) => controlsOf(state, sessionId).endedTasks[subagent.id] === true)
  const [text, setText] = useState("")
  const [restored, setRestored] = useState(false)
  const [guide, dispatch] = useReducer(guideTransition, { kind: "editing" })
  const [delivery, setDelivery] = useState<Delivery | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [more, setMore] = useState(false)
  const submitting = useRef(false)
  const stopping = subagent.stopping === true
  const target: GuideTarget = { task_id: subagent.id, kind: "agent", state: stopping ? "cancelling" : "running" }
  const reason = supported ? guidanceReason(target) : GUIDE_UNSUPPORTED
  const unavailable = !ready || reason !== null
  const busy = guide.kind === "sending"

  useEffect(() => setDelivery((was) => was && nextDelivery(was, waiting)), [waiting])
  useEffect(() => {
    if (!returned?.length || ended || unavailable) return
    const back = store.getState().takeReturnedGuidance(sessionId, subagent.id)
    if (back === null) return
    setText((current) => (current.trim() ? `${current}${RETURNED_SEPARATOR}${back}` : back))
    setRestored(true)
  }, [returned, ended, unavailable, store, sessionId, subagent.id])

  async function send(interrupt: boolean) {
    if (submitting.current || unavailable) return
    submitting.current = true
    try {
      const result = await store.getState().guideTask(sessionId, subagent.id, text, interrupt)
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

  function stop() {
    setActionError(null)
    store.getState().stopChild(sessionId, subagent.id, "subagent").catch((failure: unknown) => setActionError(errorMessage(failure)))
  }

  async function background() {
    setActionError(null)
    try {
      const answer = await store.getState().backgroundChild(sessionId, subagent.id)
      if (answer !== null) setActionError(backgroundAnswerText(answer))
    } catch (failure) {
      setActionError(failure instanceof Error ? failure.message : BACKGROUND_FAILED)
    }
  }

  return (
    <View testID="child-composer" className="gap-2 border-t border-border pt-2">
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
        className="max-h-32 min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
      />
      <Text className="text-xs text-muted-foreground">{reason ?? GUIDE_HINT}</Text>
      {guide.kind === "confirming" ? (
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
      ) : (
        <>
          <View className="flex-row items-center gap-2">
            <SheetButton testID="guide-send" tone="primary" icon={icons.guide} label={busy ? SENDING_GUIDANCE : SEND_GUIDANCE} disabled={unavailable || busy || !text.trim()} onPress={() => submit(false)} />
            <Pressable testID="child-more" accessibilityRole="button" accessibilityState={{ expanded: more }} onPress={() => setMore(!more)} className="min-h-11 flex-row items-center gap-1 px-2">
              <FoldMark open={more} />
              <Text className="text-sm text-muted-foreground">{TASK_CONTROLS}</Text>
            </Pressable>
          </View>
          {more && <Buttons>
            <SheetButton testID="guide-replace" label={REPLACE} disabled={unavailable || busy || !text.trim()} onPress={() => submit(true)} />
            {canBackground && <SheetButton icon={icons.background} label={subagent.backgrounding ? BACKGROUNDING_CHILD : BACKGROUND_CHILD} disabled={subagent.backgrounding} onPress={() => void background()} />}
            <SheetButton testID="child-stop" icon={icons.stop} label={stopping ? STOPPING_CHILD : STOP_CHILD} disabled={!ready || stopping} onPress={stop} />
          </Buttons>}
        </>
      )}
      {restored && <Text accessibilityLiveRegion="polite" testID="guidance-returned" className="text-sm text-foreground">{GUIDANCE_RETURNED_TEXT}</Text>}
      {guide.kind === "editing" && <ErrorText text={guide.error} />}
      <ErrorText text={actionError} />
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
 * own, with what it said last, the guidance waiting for it, and while it runs
 * a way to guide, replace or stop it. A child the session drew no row for,
 * as one in the background, stands on its listed `task`. Back closes it. */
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
        <View testID="child-sheet" className="flex-1 gap-2 bg-background px-3" style={{ paddingTop: insets.top, paddingBottom: insets.bottom }}>
          <ScrollView horizontal showsHorizontalScrollIndicator={false} className="grow-0" contentContainerClassName="items-center gap-1">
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
          <View className="min-w-0 px-1">
            <Text accessibilityRole="header" numberOfLines={1} className="text-base font-semibold text-foreground">{label}</Text>
            <Text testID="child-state" className={`text-xs ${standing.tone === "failed" ? "text-destructive" : "text-muted-foreground"}`}>{standing.word}</Text>
            {subagent && <ChildFacts sessionId={sessionId} subagent={subagent} />}
          </View>
          {earlier !== null && (
            <Buttons>
              <SheetButton testID="load-earlier" label={loadingEarlier ? LOADING_EARLIER : LOAD_EARLIER} disabled={loadingEarlier} onPress={() => store.getState().readEarlier(sessionId, subagentId)} />
            </Buttons>
          )}
          <RowScopeContext value={scope}>
            <RowServices rootSessionId={sessionId} sessionId={callSessionId}>
              {projectedOnly ? <CallList sessionId={sessionId} keys={projected} /> : <MessageList sessionId={sessionId} running={working} source={source} footers />}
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
          {subagent && working && <ChildGuide sessionId={sessionId} subagent={subagent} ready={ready} waiting={waiting.length} />}
        </View>
      </KeyboardAvoidingView>
    </Modal>
  )
}
