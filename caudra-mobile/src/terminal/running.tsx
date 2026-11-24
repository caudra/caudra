import { useCallback } from "react"
import { View } from "react-native"
import { router, useFocusEffect } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { nodeOf } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { useServerName } from "~/servers/use-server-name"
import { linkedMachines, remoteMachines, servesTerminals, shownTerminals, terminalKey, useApp, type AppState } from "@/store"
import { terminalLabel, type TerminalInfo } from "@/terminal/api"
import { terminalHref, TERMINALS_ROUTE } from "~/navigation/routes"
import { TerminalPills, terminalPlace } from "~/terminal/rows"
import { ALL_TERMINALS } from "~/terminal/switcher"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { SectionHeader } from "~/ui/section-header"

export const RUNNING_TERMINALS = "Terminals"

function runningTerminals(state: AppState): TerminalInfo[] {
  return shownTerminals(state).filter((terminal) => !terminal.exited)
}

export function useAnyRunningTerminal(): boolean {
  return useApp((state) => runningTerminals(state).length > 0)
}

/** Lists the terminals of each linked machine that runs them for this server. The event stream tells the server's own. */
export function useRefreshTerminals(): () => Promise<void> {
  const online = useApp((state) => state.connection === "online")
  const serving = useApp((state) => linkedMachines(state).some(servesTerminals))
  const refreshTerminals = useApp((state) => state.refreshTerminals)
  return useCallback(async () => {
    if (!online || !serving) return
    await refreshTerminals().catch((error: unknown) => console.debug("Caudra could not list the linked machines' terminals", error))
  }, [online, serving, refreshTerminals])
}

function RunningRow({ terminal, remotes }: { terminal: TerminalInfo; remotes: LinkedNode[] }) {
  const node = nodeOf(terminal)
  const key = terminalKey(terminal.id, node)
  const title = useApp((state) => state.terminalStatus[key]?.title) ?? terminalLabel(terminal)
  const serverName = useServerName()
  return (
    <View className="border-b border-border px-3">
      <ListRow testID={`home-terminal-${key}`} icon={icons.terminal} title={title} pills={<TerminalPills terminal={terminal} />}
        meta={terminalPlace(terminal, remotes, serverName)} onPress={() => router.push(terminalHref(node, terminal.id))} />
    </View>
  )
}

/** Home's running terminals of every machine, which it lists again each time home shows. */
export function RunningTerminals() {
  const terminals = useApp(useShallow(runningTerminals))
  const remotes = useApp(useShallow(remoteMachines))
  const refresh = useRefreshTerminals()
  useFocusEffect(useCallback(() => void refresh(), [refresh]))
  if (terminals.length === 0) return null
  return (
    <View testID="home-terminals">
      <SectionHeader label={RUNNING_TERMINALS} more={{ testID: "home-all-terminals", label: ALL_TERMINALS, onPress: () => router.push(TERMINALS_ROUTE) }} />
      {terminals.map((terminal) => <RunningRow key={terminalKey(terminal.id, nodeOf(terminal))} terminal={terminal} remotes={remotes} />)}
    </View>
  )
}
