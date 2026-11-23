import { useContext, useState } from "react"
import { router, useIsFocused, type Href } from "expo-router"

import { BTW_CATCHUP_FEATURE } from "@/acp/controls"
import { openSidePrompt } from "@/btw/commands"
import { btwRunning, CATCHUP_QUESTION, EMPTY_THREAD } from "@/btw/reducer"
import { nodeOf } from "@/lib/node"
import { newTerminalRefusal, sessionFeatures, sessionWritable, StoreContext, useApp } from "@/store"
import { changesHref, terminalHref } from "~/navigation/routes"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { receiptHref } from "~/receipt/link"
import { RECEIPT_LABEL } from "@/receipt/review"
import { nativeNotifier } from "~/servers/notifier"
import { runningShell } from "~/terminal/pick"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"

const CHANGES = "Changes"
const TERMINAL = "Terminal"

/** The session controls' ways out: a catch-up question, the changed files, the receipt, and a shell in the session's
 * directory. Each closes the sheet before it leaves, so the sheet never stays over the next screen. */
export function ChatActions({ sessionId, onClose }: { sessionId: string; onClose: () => void }) {
  const store = useContext(StoreContext)
  const node = useApp((state) => nodeOf(state.sessions[sessionId]))
  const cwd = useApp((state) => state.sessions[sessionId]?.cwd ?? null)
  const terminalAllowed = useApp((state) => newTerminalRefusal(state, node) === null)
  const catchUp = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_CATCHUP_FEATURE))
  const canAsk = useApp((state) => sessionWritable(state, sessionId) && state.sessions[sessionId]?.readiness === "ready" && !btwRunning(state.btwThreads[sessionId] ?? EMPTY_THREAD))
  const shellCwd = terminalAllowed ? cwd : null
  const [starting, setStarting] = useState(false)
  const current = useCurrentCheck(useIsFocused(), store)

  function go(href: Href) {
    onClose()
    router.push(href)
  }

  async function showShell(directory: string) {
    if (store === null) return
    const { terminals, openTerminal } = store.getState()
    const running = runningShell(terminals, node, directory)
    if (running !== null) {
      go(terminalHref(node, running.id))
      return
    }
    const still = current()
    setStarting(true)
    let started
    try {
      started = await openTerminal(directory, undefined, node)
    } finally {
      setStarting(false)
    }
    if (!still()) return
    if (typeof started === "string") nativeNotifier.error(started)
    else go(terminalHref(node, started.id))
  }

  return (
    <>
      {catchUp && <ListRow testID="chat-catchup" icon={icons.question} title={CATCHUP_QUESTION} disabled={!canAsk} onPress={() => {
        if (store === null) return
        onClose()
        openSidePrompt(store.getState(), sessionId, { catchUp: true, text: "" })
      }} />}
      <ListRow testID="chat-changes" icon={icons.changes} title={CHANGES} chevron onPress={() => go(changesHref(node, sessionId))} />
      <ListRow testID="chat-receipt" icon={icons.diff} title={RECEIPT_LABEL} chevron onPress={() => go(receiptHref(node, sessionId))} />
      {shellCwd !== null && <ListRow testID="chat-terminal" icon={icons.terminal} title={TERMINAL} chevron disabled={starting} onPress={() => void showShell(shellCwd)} />}
    </>
  )
}
