import { useContext, useMemo, useState, type ReactNode } from "react"
import { Alert, Text, View } from "react-native"
import { useIsFocused } from "expo-router"

import { APPROVAL_NEEDED, askPosition, asideText, DEFERRED_QUESTION, NEXT_ASK, PREVIOUS_ASK, QUESTION, SEAT_LABEL, SHOW_ASIDE } from "@/chat/ask-words"
import { askDraftKey, isDeferred } from "@/chat/question"
import type { Ask, RequestId } from "@/chat/types"
import { safePreview, type Answer, type AskSeat } from "@/headless/asks"
import { askingChild } from "@/chat/children/session"
import { sessionWritable, StoreContext, useApp } from "@/store"
import { BottomSheet, SheetButton } from "~/asks/controls"
import { FormCard } from "~/asks/form"
import { PermissionCard } from "~/asks/permission"
import { QuestionCard } from "~/asks/question"
import { AttendAsk } from "~/chat/rows"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const ANSWER_ASKS = "Answer"
const NONE_CLOSED: ReadonlySet<RequestId> = new Set()

function AskCard({ ask, seat }: { ask: Ask; seat: AskSeat }) {
  const store = useContext(StoreContext)
  const child = askingChild(ask)
  const name = useApp((state) => state.sessions[seat.sessionId]?.subagents.find((row) => row.id === child)?.label)
  const answer: Answer = (id, reply) => {
    const state = store?.getState()
    if (state?.connection !== "online") {
      Alert.alert("Answer not sent", "Your phone is offline. Reconnect and answer the request again.")
      return
    }
    if (!sessionWritable(state, seat.sessionId) || !state.sessions[seat.sessionId]?.asks.includes(ask)) return
    state.answer(id, reply)
  }
  switch (ask.kind) {
    case "permission":
      return <PermissionCard ask={ask} answer={answer} asker={name || child || ask.childSessionId || "the root agent"} />
    case "form":
      return <FormCard ask={ask} answer={answer} />
    case "question":
      if (!safePreview(ask.questions)) return <Text className="text-foreground">Review this question on the computer.</Text>
      return <QuestionCard ask={ask} answer={answer} seat={seat} />
  }
}

function heading(ask: Ask): string {
  if (ask.kind === "permission") return APPROVAL_NEEDED
  return isDeferred(ask) ? DEFERRED_QUESTION : QUESTION
}

function Stepper({ index, total, step }: { index: number; total: number; step: (by: number) => void }) {
  return (
    <View className="flex-row items-center">
      <IconButton icon={icons.previous} label={PREVIOUS_ASK} onPress={() => step(-1)} />
      <Text testID="ask-position" className="text-xs text-muted-foreground">
        {askPosition(index, total)}
      </Text>
      <IconButton icon={icons.forward} label={NEXT_ASK} onPress={() => step(1)} />
    </View>
  )
}

/** What waits on the person, above the composer: a sheet with one open ask
 * at a time and a way to step through the rest. A new ask opens the sheet;
 * closing it leaves a bar that opens it again, as does an ask's row in the
 * conversation. Questions put aside wait off the sheet until shown. */
export function AttentionSeat({ sessionId, asks: open, writable, children }: { sessionId: string; asks: readonly Ask[]; writable: boolean; children: ReactNode }) {
  const drafts = useApp((state) => state.askDrafts[sessionId])
  const editAsk = useApp((state) => state.editAsk)
  const [picked, setPicked] = useState<RequestId | null>(null)
  const [closed, setClosed] = useState(NONE_CLOSED)
  const focused = useIsFocused()
  const aside = (ask: Ask) => drafts?.[askDraftKey(ask)]?.aside === true
  const asks = useMemo(() => open.filter((ask) => drafts?.[askDraftKey(ask)]?.aside !== true), [open, drafts])
  const setAside = (ask: Ask, on: boolean) => editAsk(sessionId, askDraftKey(ask), { aside: on })
  const waitingAside = open.length - asks.length
  const deferred = open.filter(isDeferred)
  const index = Math.max(0, asks.findIndex((ask) => ask.requestId === picked))
  const ask = asks[index] as Ask | undefined
  const following = ask === undefined ? -1 : deferred.indexOf(ask)
  const next =
    following < 0 || deferred.length < 2
      ? null
      : () => {
          const target = deferred[(following + 1) % deferred.length]
          if (aside(target)) setAside(target, false)
          setPicked(target.requestId)
        }
  const seat: AskSeat = { sessionId, next, putAside: () => deferred.forEach((each) => setAside(each, true)) }
  const visible = focused && writable && asks.some((each) => !closed.has(each.requestId))
  const attend = (requestId: RequestId) => {
    const at = open.find((each) => each.requestId === requestId)
    if (at !== undefined && aside(at)) setAside(at, false)
    setPicked(requestId)
    setClosed(NONE_CLOSED)
  }
  const close = () => setClosed(new Set(asks.map((each) => each.requestId)))
  const step = (by: number) => setPicked(asks[(index + by + asks.length) % asks.length].requestId)
  return (
    <AttendAsk value={attend}>
      {children}
      {writable && open.length > 0 && !visible && (
        <View testID="asks-waiting" className="flex-row items-center gap-2 border-t border-border bg-muted px-4 py-1">
          <Text className="min-w-0 flex-1 text-sm text-foreground">{asks.length > 0 ? SEAT_LABEL : asideText(waitingAside)}</Text>
          <SheetButton
            testID="asks-open"
            label={asks.length > 0 ? ANSWER_ASKS : SHOW_ASIDE}
            onPress={() => (asks.length > 0 ? setClosed(NONE_CLOSED) : open.filter(aside).forEach((each) => setAside(each, false)))}
          />
        </View>
      )}
      <BottomSheet testID="attention-seat" visible={visible} onClose={close}>
        {ask !== undefined && (
          <>
            <View className="flex-row items-center justify-between">
              <View className="flex-row items-center gap-2">
                <Icon icon={ask.kind === "permission" ? icons.permission : icons.question} size="sm" className="text-muted-foreground" />
                <Text className="text-sm font-medium text-muted-foreground">{heading(ask)}</Text>
              </View>
              {asks.length > 1 && <Stepper index={index} total={asks.length} step={step} />}
            </View>
            <AskCard key={String(ask.requestId)} ask={ask} seat={seat} />
          </>
        )}
      </BottomSheet>
    </AttendAsk>
  )
}
