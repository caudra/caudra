import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { useMemo, useState } from "react"
import { Text, TextInput, useWindowDimensions, View } from "react-native"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, sideCommandRefusal, SUMMARIZE_COMMAND } from "@/btw/commands"
import { btwRunning, btwTask, BTW_STILL_ANSWERING, EMPTY_THREAD } from "@/btw/reducer"
import { ANSWERING, ASK, NEW_THREAD, SIDE_DESCRIPTION, SIDE_PLACEHOLDER, SIDE_QUESTION } from "@/btw/words"
import { useBtwTranscript } from "@/chat/transcript"
import { lastKey } from "@/chat/turns"
import { sessionFeatures, useApp } from "@/store"
import { Buttons, SheetButton, SheetFooter, SheetFrame, SheetTitle } from "~/asks/controls"
import { MessageList } from "~/chat/message-list"
import { FoldScope, RowServices } from "~/chat/services"
import { RowScopeContext } from "~/chat/sheets"
import { nativeNotifier } from "~/servers/notifier"
import { icons } from "~/ui/icons"

const NO_COMMANDS: AvailableCommand[] = []
const FORGET = "Forget"
const STOP = "Stop"
const STOP_FAILED = "Could not stop the side question."
/** A sheet holding a thread takes its full height, since the list in it sizes to the sheet. */
const FILLED_FRACTION = 0.85

export function BtwSheet({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const open = useApp((state) => state.btwOpen === sessionId)
  return open ? <OpenThread key={sessionId} sessionId={sessionId} ready={ready} /> : null
}

/** The side thread as one conversation in the chat's own list, its folds and
 * place apart from the chat's, over a composer that asks, stops the answer
 * running, or starts the thread over. */
function OpenThread({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const [draft, setDraft] = useState("")
  const { height } = useWindowDimensions()
  const thread = useApp((state) => state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const askBtw = useApp((state) => state.askBtw)
  const stopBtw = useApp((state) => state.stopBtw)
  const receiveBtw = useApp((state) => state.receiveBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const listed = useApp((state) => state.commands[sessionId] ?? NO_COMMANDS)
  const commands = useMemo(
    () => btwCommands(features, listed).filter((command) => command !== SUMMARIZE_COMMAND),
    [features, listed]
  )
  const transcript = useBtwTranscript(sessionId)
  const running = btwRunning(thread)
  const followed = thread.exchanges.at(-1)
  const waiting = followed?.outcome === "pending" && lastKey(followed.answer.turns) === null
  const canReset = !running && thread.exchanges.length > 0
  const newThreads = commands.some((command) => command.name === "new")
  const close = () => setBtwOpen(null)
  const reset = () => receiveBtw(sessionId, { type: "new-thread" })
  const stop = () => void stopBtw(sessionId).catch((error: unknown) => nativeNotifier.error(error instanceof Error ? error.message : STOP_FAILED))

  function ask() {
    const text = draft.trim()
    if (!ready || running || !text) return
    const line = btwLine(text, commands, listed)
    if (line.type === "refused") return nativeNotifier.error(sideCommandRefusal(line.name))
    setDraft("")
    const taskId = features.includes(BTW_TASKS_FEATURE) ? btwTask(thread) : undefined
    if (line.type === "new-thread") {
      reset()
      if (line.question) void askBtw(sessionId, line.question)
    } else if (line.type === "catch-up") void askBtw(sessionId, "", taskId, undefined, { catchUp: line.focus })
    else if (line.type === "ask") void askBtw(sessionId, line.question, taskId)
  }

  return (
    <SheetFrame visible onClose={close} testID="btw-sheet" header={<>
      <SheetTitle>{SIDE_QUESTION}</SheetTitle>
      <Text className="text-xs text-muted-foreground">{SIDE_DESCRIPTION}</Text>
    </>}>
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
        <TextInput testID="btw-input" multiline value={draft} onChangeText={setDraft} accessibilityLabel={SIDE_QUESTION} placeholder={SIDE_PLACEHOLDER}
          placeholderTextColorClassName="accent-muted-foreground" className="min-h-11 max-h-40 rounded-md border border-border px-3 py-2 text-base text-foreground" />
        {running && !!draft.trim() && <Text testID="btw-busy" accessibilityLiveRegion="polite" className="text-sm text-muted-foreground">{BTW_STILL_ANSWERING}</Text>}
        <Buttons>
          {newThreads && <SheetButton label={NEW_THREAD} tone="ghost" disabled={!canReset} onPress={reset} />}
          {newThreads && <SheetButton label={FORGET} tone="ghost" disabled={!canReset} onPress={() => { reset(); close() }} />}
          {running && <SheetButton testID="btw-stop" icon={icons.stop} label={STOP} onPress={stop} />}
          <SheetButton label={ASK} tone="primary" disabled={!ready || running || !draft.trim()} onPress={ask} />
        </Buttons>
      </SheetFooter>
    </SheetFrame>
  )
}
