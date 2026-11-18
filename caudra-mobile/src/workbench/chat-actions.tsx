import { useContext, useState } from "react"
import { View, type ColorValue } from "react-native"
import { router } from "expo-router"

import { CHANGES_FEATURE } from "@/acp/changes"
import { nodeOf } from "@/lib/node"
import { newTerminalRefusal, sessionFeatures, StoreContext, useApp } from "@/store"
import { changesHref, terminalHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { runningShell, startedShell } from "~/terminal/pick"
import { HeaderAction } from "~/workbench/header-action"

const CHANGES = "Changes"
const TERMINAL = "Terminal"
const NOT_STARTED = "The server started no terminal."

/** The chat header's ways out to the session's changed files and to a shell in its directory. */
export function ChatActions({ sessionId, tint }: { sessionId: string; tint: ColorValue | undefined }) {
  const store = useContext(StoreContext)
  const node = useApp((state) => nodeOf(state.sessions[sessionId]))
  const cwd = useApp((state) => state.sessions[sessionId]?.cwd ?? null)
  const changes = useApp((state) => sessionFeatures(state, sessionId).includes(CHANGES_FEATURE))
  const terminalAllowed = useApp((state) => newTerminalRefusal(state, node) === null)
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
      {changes && <HeaderAction testID="chat-changes" label={CHANGES} tint={tint} onPress={() => router.push(changesHref(node, sessionId))} />}
      {shellCwd !== null && <HeaderAction testID="chat-terminal" label={TERMINAL} tint={tint} disabled={starting} onPress={() => void showShell(shellCwd)} />}
    </View>
  )
}
