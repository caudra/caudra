import { useContext, useState } from "react"
import { View, type ColorValue } from "react-native"
import { router } from "expo-router"

import { BTW_CATCHUP_FEATURE } from "@/acp/controls"
import { openSidePrompt } from "@/btw/commands"
import { btwRunning, CATCHUP_QUESTION, EMPTY_THREAD } from "@/btw/reducer"
import { nodeOf } from "@/lib/node"
import { newTerminalRefusal, sessionFeatures, sessionWritable, StoreContext, useApp } from "@/store"
import { changesHref, terminalHref } from "~/navigation/routes"
import { receiptHref } from "~/receipt/link"
import { RECEIPT_LABEL } from "@/receipt/review"
import { nativeNotifier } from "~/servers/notifier"
import { runningShell, startedShell } from "~/terminal/pick"
import { icons } from "~/ui/icons"
import { HeaderAction } from "~/workbench/header-action"

const CHANGES = "Changes"
const TERMINAL = "Terminal"
const NOT_STARTED = "The server started no terminal."

/** The chat header's ways out to the session's changed files and to a shell in its directory. */
export function ChatActions({ sessionId, tint }: { sessionId: string; tint: ColorValue | undefined }) {
  const store = useContext(StoreContext)
  const receiptTitle = useApp(state => state.sessions[sessionId]?.title || state.known[sessionId]?.title || state.known[sessionId]?.name || sessionId)
  const node = useApp((state) => nodeOf(state.sessions[sessionId]))
  const cwd = useApp((state) => state.sessions[sessionId]?.cwd ?? null)
  const terminalAllowed = useApp((state) => newTerminalRefusal(state, node) === null)
  const catchUp = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_CATCHUP_FEATURE))
  const canAsk = useApp((state) => sessionWritable(state, sessionId) && state.sessions[sessionId]?.readiness === "ready" && !btwRunning(state.btwThreads[sessionId] ?? EMPTY_THREAD))
  const shellCwd = terminalAllowed ? cwd : null
  const [starting, setStarting] = useState(false)

  async function showShell(directory: string) {
    if (store === null) return
    const { terminals, openTerminal } = store.getState()
    const running = runningShell(terminals, node, directory)
    if (running !== null) {
      router.push(terminalHref(node, running.id))
      return
    }
    setStarting(true)
    try {
      await openTerminal(directory, undefined, node)
    } finally {
      setStarting(false)
    }
    const after = store.getState()
    const started = startedShell(terminals, after.terminals, node, directory)
    if (started === null) nativeNotifier.error(after.terminalError ?? NOT_STARTED)
    else router.push(terminalHref(node, started.id))
  }

  return (
    <View className="flex-row">
      {catchUp && <HeaderAction testID="chat-catchup" label={CATCHUP_QUESTION} icon={icons.question} tint={tint} disabled={!canAsk} onPress={() => store && openSidePrompt(store.getState(), sessionId, { catchUp: true, text: "" })} />}
      <HeaderAction testID="chat-changes" label={CHANGES} icon={icons.changes} tint={tint} onPress={() => router.push(changesHref(node, sessionId))} />
      <HeaderAction testID="chat-receipt" label={`${RECEIPT_LABEL}: ${receiptTitle}`} icon={icons.diff} tint={tint} onPress={() => router.push(receiptHref(node, sessionId))} />
      {shellCwd !== null && <HeaderAction testID="chat-terminal" label={TERMINAL} icon={icons.terminal} tint={tint} disabled={starting} onPress={() => void showShell(shellCwd)} />}
    </View>
  )
}
