import { useCallback, useContext, useState, type ReactNode } from "react"
import { RefreshControl, ScrollView, View } from "react-native"
import { router, Stack, useFocusEffect } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { errorMessage } from "@/lib/error-message"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { newTerminalRefusal, remoteMachines, StoreContext, useApp } from "@/store"
import { terminalLabel, type TerminalInfo } from "@/terminal/api"
import { terminalHref } from "~/navigation/routes"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { ServerScreen } from "~/servers/server-screen"
import { DirectoryChoice, MachineChoice, OFFLINE, useStartTerminal } from "~/terminal/new-terminal"
import { TerminalPills, terminalMeta } from "~/terminal/rows"
import { ActionMenu } from "~/ui/action-menu"
import { confirmAction } from "~/ui/confirm-action"
import { EmptyState } from "~/ui/empty-state"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { MotionView, ROW_MOTION } from "~/ui/motion"
import { useBottomInset } from "~/ui/bottom-inset"

const TITLE = "Terminals"
const NEW = "New shell"
const END = "End"
const MORE_FOR = "More for"
const NO_TERMINALS = "No terminals on this machine."

function TerminalRow({ terminal, disabled, end }: { terminal: TerminalInfo; disabled: boolean; end: () => void }) {
  const label = terminalLabel(terminal)
  const [menu, setMenu] = useState(false)
  function askEnd() {
    if (terminal.exited) end()
    else
      confirmAction(`End ${label}?`, `This stops the running terminal in ${terminal.cwd}.`, END, end)
  }
  return (
    <MotionView {...ROW_MOTION} testID={`terminal-row-${terminal.id}`} className="border-b border-border py-1">
      <ListRow testID={`terminal-${terminal.id}`} icon={icons.terminal} title={label} disabled={disabled}
        pills={<TerminalPills terminal={terminal} />} meta={terminalMeta(terminal)}
        onPress={() => router.push(terminalHref(nodeOf(terminal), terminal.id))}
        menu={{ testID: `terminal-more-${terminal.id}`, label: `${MORE_FOR} ${label}`, onPress: () => setMenu(true) }} />
      {menu && <ActionMenu title={label} visible testID={`terminal-menu-${terminal.id}`} onClose={() => setMenu(false)}
        actions={[{ testID: `terminal-end-${terminal.id}`, icon: icons.stop, title: `${END} ${label}`, disabled, onPress: askEnd }]} />}
    </MotionView>
  )
}

function MachineTerminals({ machine, children }: { machine?: LinkedNode; children: ReactNode }) {
  const bottomInset = useBottomInset()
  const store = useContext(StoreContext)!
  const node = machine?.id ?? SELF_NODE
  const online = useApp((state) => state.connection === "online")
  const terminals = useApp(useShallow((state) => state.terminals.filter((terminal) => nodeOf(terminal) === node)))
  const refusal = useApp((state) => newTerminalRefusal(state, node))
  const [choosing, setChoosing] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [focused, setFocused] = useState(false)
  const { starting, start } = useStartTerminal(node, useCurrentCheck(focused))
  const allowed = online && refusal === null

  const refresh = useCallback(async () => {
    if (!online) return
    const state = store.getState()
    setRefreshing(true)
    setError(null)
    try {
      await Promise.all([state.refreshNodes(), allowed && state.refreshTerminals(node)])
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setRefreshing(false)
    }
  }, [allowed, node, online, store])

  useFocusEffect(
    useCallback(() => {
      setFocused(true)
      void refresh()
      return () => setFocused(false)
    }, [refresh])
  )

  function choose(cwd: string) {
    setError(null)
    void start(cwd, (refused) => (refused === null ? setChoosing(false) : setError(refused)))
  }

  async function end(id: number) {
    setError(null)
    await store.getState().closeTerminal(id, node)
    const after = store.getState()
    if (after.terminals.some((terminal) => terminal.id === id && nodeOf(terminal) === node)) setError(after.terminalError)
  }

  return (
    <ScrollView
      className="flex-1 bg-background"
      contentContainerClassName="gap-3 p-4"
      contentContainerStyle={bottomInset}
      refreshControl={<RefreshControl refreshing={refreshing} onRefresh={refresh} />}
    >
      <Stack.Screen options={{ title: TITLE }} />
      {children}
      <View className="items-start">
        <IconButton
          icon={icons.add}
          label={NEW}
          chipLabel={NEW}
          disabled={!allowed || starting}
          onPress={() => {
            if (!choosing) void store.getState().refreshProjects()
            setChoosing(!choosing)
          }}
        />
      </View>
      {allowed && choosing && <DirectoryChoice node={node} instances={machine?.instances} disabled={starting || refreshing} onChoose={choose} />}
      {!allowed && <Notice tone="warning" text={refusal ?? OFFLINE} />}
      {error && <Notice testID="terminals-error" tone="danger" text={error} />}
      {allowed && !error && !refreshing && terminals.length === 0 && <EmptyState testID="terminals-none" icon={icons.terminal} text={NO_TERMINALS} />}
      <View>
        {terminals.map((terminal) => (
          <TerminalRow key={terminal.id} terminal={terminal} disabled={!allowed} end={() => void end(terminal.id)} />
        ))}
      </View>
    </ScrollView>
  )
}

function Terminals() {
  const remotes = useApp(useShallow(remoteMachines))
  const [chosen, setNode] = useState<NodeId>(SELF_NODE)
  const machine = remotes.find((remote) => remote.id === chosen)
  const node = machine?.id ?? SELF_NODE
  return (
    <MachineTerminals key={node} machine={machine}>
      <MachineChoice remotes={remotes} chosen={node} onChoose={setNode} />
    </MachineTerminals>
  )
}

export default function TerminalsScreen() {
  return <ServerScreen>{() => <Terminals />}</ServerScreen>
}
