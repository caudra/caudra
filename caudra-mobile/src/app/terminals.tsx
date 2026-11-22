import { useCallback, useContext, useState, type ReactNode } from "react"
import { Pressable, RefreshControl, ScrollView, Text, View } from "react-native"
import { router, Stack, useFocusEffect } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { errorMessage } from "@/lib/error-message"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { newTerminalRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { terminalLabel, type TerminalInfo } from "@/terminal/api"
import { terminalHref } from "~/navigation/routes"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { ServerScreen } from "~/servers/server-screen"
import { THIS_MACHINE } from "~/sessions/new-session"
import { shellDirectories } from "~/terminal/pick"
import { ActionMenu } from "~/ui/action-menu"
import { confirmAction } from "~/ui/confirm-action"
import { EmptyState } from "~/ui/empty-state"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { StatusPill } from "~/ui/status-pill"
import { MotionView, ROW_MOTION } from "~/ui/motion"
import { useBottomInset } from "~/ui/bottom-inset"

const TITLE = "Terminals"
const NEW = "New shell"
const END = "End"
const MORE_FOR = "More for"
const MACHINE = "Machine"
const CHOOSE_DIRECTORY = "Choose a directory"
const LOADING_DIRECTORIES = "Loading directories…"
const NO_DIRECTORIES = "No known directories."
const OFFLINE = "The server is offline."
const NO_TERMINALS = "No terminals on this machine."
const LOGIN_SHELL = "Login shell · "
const EXITED = "Exited"
const RUNNING = "Running"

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
        pills={<StatusPill label={terminal.exited ? EXITED : RUNNING} tone={terminal.exited ? "muted" : "ok"} />}
        meta={terminal.command === null ? `${LOGIN_SHELL}${terminal.cwd}` : terminal.cwd}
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
  const projects = useApp((state) => projectsOf(state, node))
  const projectsError = useApp((state) => state.projectsError)
  const [choosing, setChoosing] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const [starting, setStarting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [focused, setFocused] = useState(false)
  const current = useCurrentCheck(focused)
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

  async function start(cwd: string) {
    const still = current()
    setStarting(true)
    setError(null)
    try {
      const started = await store.getState().openTerminal(cwd, undefined, node)
      if (!still()) return
      if (typeof started === "string") setError(started)
      else {
        setChoosing(false)
        router.push(terminalHref(node, started.id))
      }
    } finally {
      setStarting(false)
    }
  }

  async function end(id: number) {
    setError(null)
    await store.getState().closeTerminal(id, node)
    const after = store.getState()
    if (after.terminals.some((terminal) => terminal.id === id && nodeOf(terminal) === node)) setError(after.terminalError)
  }

  const directories = choosing ? shellDirectories(projects, machine?.instances) : []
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
      {allowed && choosing && (
        <View className="gap-2">
          <Text accessibilityRole="header" className="font-medium text-foreground">
            {CHOOSE_DIRECTORY}
          </Text>
          {directories.map((cwd) => (
            <ListRow key={cwd} icon={icons.folder} title={cwd} disabled={starting || refreshing} onPress={() => void start(cwd)} />
          ))}
          {directories.length === 0 && (
            <Text className="text-muted-foreground">{projectsError ?? (projects === null ? LOADING_DIRECTORIES : NO_DIRECTORIES)}</Text>
          )}
        </View>
      )}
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
      {remotes.length > 0 && (
        <View className="gap-2">
          <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">
            {MACHINE}
          </Text>
          <View accessibilityRole="radiogroup" accessibilityLabel={MACHINE} className="flex-row flex-wrap gap-2">
            {[{ id: SELF_NODE, label: THIS_MACHINE }, ...remotes].map((option) => (
              <Pressable
                key={option.id}
                accessibilityRole="radio"
                accessibilityState={{ checked: node === option.id }}
                onPress={() => setNode(option.id)}
                className={`min-h-11 flex-row items-center gap-1.5 rounded-full border px-3 ${node === option.id ? "border-primary bg-accent" : "border-border"}`}
              >
                {node === option.id && <Icon icon={icons.check} size="sm" className="text-primary" />}
                <Text className="text-sm text-foreground">{option.label}</Text>
              </Pressable>
            ))}
          </View>
        </View>
      )}
    </MachineTerminals>
  )
}

export default function TerminalsScreen() {
  return <ServerScreen>{() => <Terminals />}</ServerScreen>
}
