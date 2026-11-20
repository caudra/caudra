import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { memo, useMemo, useState } from "react"
import { Text, TextInput, View } from "react-native"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, sideCommandRefusal } from "@/btw/commands"
import { btwRunning, BTW_STILL_ANSWERING, EMPTY_THREAD, UNSEEN_QUESTION, type BtwExchange } from "@/btw/reducer"
import { aboutTask, ANSWERING, ASK, askedFrom, NEW_THREAD, SIDE_DESCRIPTION, SIDE_PLACEHOLDER, SIDE_QUESTION } from "@/btw/words"
import { ConversationRunning } from "@/chat/streaming"
import { deriveRows } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { sessionFeatures, useApp } from "@/store"
import { BottomSheet, Buttons, SheetButton } from "~/asks/controls"
import { TimelineItem } from "~/chat/rows"
import { RowScopeContext } from "~/chat/sheets"
import { nativeNotifier } from "~/servers/notifier"

const NO_COMMANDS: AvailableCommand[] = []
const FORGET = "Forget"

const Exchange = memo(function Exchange({ exchange, newThread }: { exchange: BtwExchange; newThread: boolean }) {
  const source = useMemo(() => fixedTranscript(exchange.answer), [exchange.answer])
  const rows = useMemo(() => deriveRows(null, exchange.answer).rows, [exchange.answer])
  const pending = exchange.outcome === "pending"
  return (
    <View className="gap-2">
      {newThread && <Text className="text-center text-xs text-muted-foreground">{NEW_THREAD}</Text>}
      <Text className="max-w-[90%] self-end rounded-lg bg-muted px-3 py-2 text-foreground">{exchange.question ?? UNSEEN_QUESTION}</Text>
      {exchange.from && <Text className="self-end text-xs text-muted-foreground">{askedFrom(exchange.from)}</Text>}
      {exchange.taskId && <Text className="self-end text-xs text-muted-foreground">{aboutTask(exchange.taskId)}</Text>}
      <TranscriptContext value={source}>
        <ConversationRunning value={pending}>
          {rows.map((row) => <TimelineItem key={row.key} row={row} />)}
        </ConversationRunning>
      </TranscriptContext>
      {pending && !rows.length && <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{ANSWERING}</Text>}
    </View>
  )
})

export function BtwSheet({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const open = useApp((state) => state.btwOpen === sessionId)
  return open ? <OpenThread key={sessionId} sessionId={sessionId} ready={ready} /> : null
}

function OpenThread({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const [draft, setDraft] = useState("")
  const thread = useApp((state) => state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const askBtw = useApp((state) => state.askBtw)
  const receiveBtw = useApp((state) => state.receiveBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const listed = useApp((state) => state.commands[sessionId] ?? NO_COMMANDS)
  const commands = useMemo(() => btwCommands(features, listed), [features, listed])
  const running = btwRunning(thread)
  const canReset = !running && thread.exchanges.length > 0
  const newThreads = commands.some((command) => command.name === "new")
  const close = () => setBtwOpen(null)
  const reset = () => receiveBtw(sessionId, { type: "new-thread" })

  function ask() {
    const text = draft.trim()
    if (!ready || running || !text) return
    const line = btwLine(text, commands, listed)
    if (line.type === "refused") return nativeNotifier.error(sideCommandRefusal(line.name))
    setDraft("")
    const taskId = features.includes(BTW_TASKS_FEATURE) ? thread.exchanges.at(-1)?.taskId : undefined
    if (line.type === "new-thread") {
      reset()
      if (line.question) void askBtw(sessionId, line.question)
    } else if (line.type === "catch-up") void askBtw(sessionId, "", taskId, undefined, { catchUp: line.focus })
    else void askBtw(sessionId, line.question, taskId)
  }

  return (
    <BottomSheet visible onClose={close} testID="btw-sheet">
      <Text accessibilityRole="header" className="text-base font-semibold text-foreground">{SIDE_QUESTION}</Text>
      <Text className="text-sm text-muted-foreground">{SIDE_DESCRIPTION}</Text>
      <RowScopeContext value={null}>
        {thread.exchanges.map((exchange, index) => {
          const before = thread.exchanges[index - 1]?.threadId
          return <Exchange key={exchange.key} exchange={exchange} newThread={before !== undefined && exchange.threadId !== undefined && before !== exchange.threadId} />
        })}
      </RowScopeContext>
      <TextInput testID="btw-input" multiline value={draft} onChangeText={setDraft} accessibilityLabel={SIDE_QUESTION} placeholder={SIDE_PLACEHOLDER}
        placeholderTextColorClassName="accent-muted-foreground" className="min-h-11 max-h-40 rounded-md border border-border px-3 py-2 text-base text-foreground" />
      {running && !!draft.trim() && <Text className="text-sm text-muted-foreground">{BTW_STILL_ANSWERING}</Text>}
      <Buttons>
        {newThreads && <SheetButton label={NEW_THREAD} disabled={!canReset} onPress={reset} />}
        {newThreads && <SheetButton label={FORGET} disabled={!canReset} onPress={() => { reset(); close() }} />}
        <SheetButton label={ASK} tone="primary" disabled={!ready || running || !draft.trim()} onPress={ask} />
      </Buttons>
    </BottomSheet>
  )
}
