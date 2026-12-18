import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { useMemo, useState } from "react"
import { Pressable, ScrollView, Text, TextInput, useWindowDimensions, View } from "react-native"

import { BTW_SUGGEST_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, sideCommandRefusal, SUMMARIZE_COMMAND } from "@/btw/commands"
import { btwResult, btwRunning, btwTask, BTW_STILL_ANSWERING, EMPTY_THREAD, summaryRefusal, type BtwOrigin } from "@/btw/reducer"
import {
  ANSWERING, ASK, filledAnswers, NEW_THREAD, NO_SUGGESTION, NOTHING_FILLED, RESULT_ACTIONS,
  SIDE_DESCRIPTION, SIDE_PLACEHOLDER, SIDE_QUESTION, SUMMARY_ACTIONS,
} from "@/btw/words"
import { useBtwTranscript } from "@/chat/transcript"
import { lastKey } from "@/chat/turns"
import { commandSuggestions, complete, triggerAt } from "@/composer/suggestions"
import { sessionFeatures, useApp } from "@/store"
import { btwAboutOpen, btwOrigin, type BtwAbout } from "@/store/btw"
import { Buttons, SheetButton, SheetFooter, SheetFrame, SheetTitle } from "~/asks/controls"
import { MessageList } from "~/chat/message-list"
import { FoldScope, RowServices } from "~/chat/services"
import { RowScopeContext } from "~/chat/sheets"
import { nativeNotifier } from "~/servers/notifier"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const NO_COMMANDS: AvailableCommand[] = []
const FORGET = "Forget"
const STOP = "Stop"
const STOP_FAILED = "Could not stop the side question."
const ASK_ABOUT_FORM = "Ask about the question waiting for you"
const ASK_ABOUT_PLAN = "Ask about the plan"
const SUMMARIZE_LINE = `/${SUMMARIZE_COMMAND.name}`
const FILLED_FRACTION = 0.85

type Props = { sessionId: string; ready: boolean }
type Draft = { draft: string; setDraft: (text: string) => void }

export function BtwSheet({ sessionId, ready }: Props) {
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const origin = useApp((state) => state.btwOpen === sessionId ? btwOrigin(state, sessionId) : null)
  const about = useApp((state) => btwAboutOpen(state, sessionId))
  if (!origin) return null
  const key = JSON.stringify([sessionId, origin, about?.requestId])
  return <OpenThread key={key} sessionId={sessionId} ready={ready} origin={origin} about={about}
    draft={drafts[key] ?? ""} setDraft={(text) => setDrafts((all) => ({ ...all, [key]: text }))} />
}

function OpenThread({ sessionId, ready, origin, about, draft, setDraft }: Props & Draft & { origin: BtwOrigin; about?: BtwAbout }) {
  const { height } = useWindowDimensions()
  const thread = useApp((state) => state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const askBtw = useApp((state) => state.askBtw)
  const stopBtw = useApp((state) => state.stopBtw)
  const takeBtwResult = useApp((state) => state.takeBtwResult)
  const receiveBtw = useApp((state) => state.receiveBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const listed = useApp((state) => state.commands[sessionId] ?? NO_COMMANDS)
  const commands = useMemo(() => btwCommands(features, listed), [features, listed])
  const transcript = useBtwTranscript(sessionId)
  const running = btwRunning(thread)
  const followed = thread.exchanges.at(-1)
  const waiting = followed?.outcome === "pending" && lastKey(followed.answer.turns) === null
  const canReset = !running && thread.exchanges.length > 0
  const newThreads = !about && commands.some((command) => command.name === "new")
  const taskId = features.includes(BTW_TASKS_FEATURE) ? btwTask(thread) : undefined
  const suggested = features.includes(BTW_SUGGEST_FEATURE) && about?.questions !== undefined
  const summarizes = features.includes(BTW_SUMMARIZE_FEATURE) && (origin !== "question" || suggested)
  const refusal = summaryRefusal(thread, origin, suggested, taskId)
  const result = btwResult(thread, origin, about?.requestId)
  const unmatched = result?.origin === "question" && result.suggestion === null
  const placeholder = about ? ASK_ABOUT_FORM : origin === "plan" ? ASK_ABOUT_PLAN : SIDE_PLACEHOLDER
  const close = () => setBtwOpen(null)
  const reset = () => receiveBtw(sessionId, { type: "new-thread" })
  const stop = () => void stopBtw(sessionId).catch((error: unknown) => nativeNotifier.error(error instanceof Error ? error.message : STOP_FAILED))

  function summarize() {
    if (origin !== "question") void askBtw(sessionId, "", taskId, undefined, { summarize: origin })
    else if (about?.questions) void askBtw(sessionId, "", about.taskId, about.context, { suggest: about.questions, requestId: about.requestId })
  }

  function apply() {
    const filled = takeBtwResult(sessionId)
    if (filled !== null) nativeNotifier.message(filled === 0 ? NOTHING_FILLED : filledAnswers(filled))
  }

  function ask() {
    const text = draft.trim()
    if (!ready || running || !text) return
    const line = about && text !== SUMMARIZE_LINE ? { type: "ask", question: text } as const : btwLine(text, commands, listed)
    if (line.type === "refused") return nativeNotifier.error(sideCommandRefusal(line.name))
    if (line.type === "summarize" && refusal) return nativeNotifier.error(refusal)
    setDraft("")
    if (line.type === "summarize") summarize()
    else if (line.type === "new-thread") {
      reset()
      if (line.question) void askBtw(sessionId, line.question)
    } else if (line.type === "catch-up") void askBtw(sessionId, "", taskId, undefined, { catchUp: line.focus })
    else if (about) void askBtw(sessionId, line.question, about.taskId, about.context)
    else void askBtw(sessionId, line.question, taskId)
  }

  return (
    <SheetFrame visible onClose={close} testID="btw-sheet" header={<View className="flex-row items-center">
      <View className="min-w-0 flex-1"><SheetTitle icon={icons.question}>{SIDE_QUESTION}</SheetTitle></View>
      {newThreads && <>
        <IconButton icon={icons.newSession} label={NEW_THREAD} disabled={!canReset} onPress={reset} />
        <IconButton icon={icons.delete} label={FORGET} disabled={!canReset} onPress={() => { reset(); close() }} />
      </>}
    </View>}>
      {!followed && <Text className="px-4 pt-3 text-sm text-muted-foreground">{SIDE_DESCRIPTION}</Text>}
      {thread.exchanges.length > 0 && (
        <View className="shrink" style={{ height: height * FILLED_FRACTION }}>
          <RowScopeContext value={null}>
            <RowServices rootSessionId={sessionId} sessionId={sessionId} sideThread>
              <FoldScope value={`${sessionId}:btw`}>
                <MessageList sessionId={sessionId} running={running} source={transcript} />
              </FoldScope>
            </RowServices>
          </RowScopeContext>
        </View>
      )}
      <SheetFooter divider={thread.exchanges.length > 0}>
        {waiting && <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{ANSWERING}</Text>}
        {running && !!draft.trim() && <Text testID="btw-busy" accessibilityLiveRegion="polite" className="text-sm text-muted-foreground">{BTW_STILL_ANSWERING}</Text>}
        {unmatched && <Text testID="btw-unmatched" accessibilityLiveRegion="polite" className="text-sm text-muted-foreground">{NO_SUGGESTION}</Text>}
        {!about && <Commands commands={commands} draft={draft} setDraft={setDraft} />}
        {(summarizes || result) && <Buttons>
          {summarizes && <SheetButton testID="btw-summarize" label={SUMMARY_ACTIONS[origin]} disabled={!ready || running || !!refusal} onPress={summarize} />}
          {result && !unmatched && <SheetButton testID="btw-use" label={RESULT_ACTIONS[result.origin]} onPress={apply} />}
        </Buttons>}
        <View className="flex-row items-end gap-1 rounded-xl border border-border p-1">
          <TextInput testID="btw-input" multiline value={draft} onChangeText={setDraft} accessibilityLabel={SIDE_QUESTION} placeholder={placeholder}
            placeholderTextColorClassName="accent-muted-foreground" className="min-h-11 max-h-32 min-w-0 flex-1 px-2 py-2.5 text-base leading-6 text-foreground" />
          {running && <IconButton testID="btw-stop" icon={icons.stop} label={STOP} onPress={stop} />}
          <SheetButton label={ASK} icon={icons.send} tone="primary" disabled={!ready || running || !draft.trim()} onPress={ask} />
        </View>
      </SheetFooter>
    </SheetFrame>
  )
}

function Commands({ commands, draft, setDraft }: Draft & { commands: AvailableCommand[] }) {
  const trigger = triggerAt(draft, draft.length)
  if (trigger?.kind !== "command") return null
  const items = commandSuggestions(commands, trigger.query)
  if (!items.length) return null
  return <ScrollView horizontal keyboardShouldPersistTaps="handled" className="grow-0" contentContainerClassName="gap-2">
    {items.map((item) => (
      <Pressable key={item.id} accessibilityRole="button" accessibilityLabel={item.label} accessibilityHint={item.detail}
        onPress={() => setDraft(complete(draft, trigger, item.insert).text)} className="min-h-11 max-w-56 justify-center rounded-md border border-border px-3 py-1 active:bg-accent">
        <Text className="text-sm text-foreground">{item.label}</Text>
        <Text numberOfLines={1} className="text-xs text-muted-foreground">{item.detail}</Text>
      </Pressable>
    ))}
  </ScrollView>
}
