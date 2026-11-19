import { useCallback, useContext, useRef, useState, type ReactNode } from "react"
import { Alert, Pressable, RefreshControl, ScrollView, Text, View } from "react-native"
import { router, Stack, useFocusEffect } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { errorMessage } from "@/lib/error-message"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { newTerminalRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { terminalLabel, type TerminalInfo } from "@/terminal/api"
import { terminalHref } from "~/navigation/routes"
import { ServerScreen } from "~/servers/server-screen"
import { shellDirectories, startedShell } from "~/terminal/pick"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const TITLE = "Terminals"
const NEW = "New shell"
const END = "End"

function TerminalRow({ terminal, disabled, end }: { terminal: TerminalInfo; disabled: boolean; end: () => void }) {
  const label = terminalLabel(terminal)
  function askEnd() {
    if (terminal.exited) end()
    else Alert.alert(`End ${label}?`, `This stops the running terminal in ${terminal.cwd}.`, [
      { text: "Cancel", style: "cancel" }, { text: END, style: "destructive", onPress: end },
    ])
  }
  return <View className="gap-1 rounded-lg border border-border p-3">
    <Text className="font-semibold text-foreground">{label}</Text>
    <Text selectable className="text-sm text-muted-foreground">{terminal.cwd}</Text>
    <Text className="text-sm text-muted-foreground">{terminal.command === null ? "Login shell · " : ""}{terminal.exited ? "Exited" : "Running"}</Text>
    <View className="mt-1 flex-row gap-2">
      <IconButton icon={icons.terminal} chipLabel="Open" label={`Open ${label}`} disabled={disabled} onPress={() => router.push(terminalHref(nodeOf(terminal), terminal.id))} />
      <IconButton icon={icons.stop} chipLabel={END} label={`End ${label}`} disabled={disabled} onPress={askEnd} />
    </View>
  </View>
}

function MachineTerminals({ machine, children }: { machine?: LinkedNode; children: ReactNode }) {
  const store = useContext(StoreContext)!
  const node = machine?.id ?? SELF_NODE
  const online = useApp(state => state.connection === "online")
  const terminals = useApp(useShallow(state => state.terminals.filter(terminal => nodeOf(terminal) === node)))
  const refusal = useApp(state => newTerminalRefusal(state, node))
  const projects = useApp(state => projectsOf(state, node))
  const projectsError = useApp(state => state.projectsError)
  const [choosing, setChoosing] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const [starting, setStarting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const focused = useRef(false)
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

  useFocusEffect(useCallback(() => {
    focused.current = true
    void refresh()
    return () => { focused.current = false }
  }, [refresh]))

  async function start(cwd: string) {
    const before = store.getState()
    setStarting(true)
    setError(null)
    try {
      await before.openTerminal(cwd, undefined, node)
      if (!focused.current) return
      const after = store.getState()
      const shell = startedShell(before.terminals, after.terminals, node, cwd)
      if (shell === null) setError(after.terminalError ?? "The server started no terminal.")
      else {
        setChoosing(false)
        router.push(terminalHref(node, shell.id))
      }
    } finally {
      setStarting(false)
    }
  }

  async function end(id: number) {
    setError(null)
    await store.getState().closeTerminal(id, node)
    const after = store.getState()
    if (after.terminals.some(terminal => terminal.id === id && nodeOf(terminal) === node)) setError(after.terminalError)
  }

  const directories = choosing ? shellDirectories(projects, machine?.instances) : []
  return <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-3 p-4 pb-12"
    refreshControl={<RefreshControl refreshing={refreshing} onRefresh={refresh} />}>
    <Stack.Screen options={{ title: TITLE }} />
    {children}
    <View className="items-start"><IconButton icon={icons.add} label={NEW} chipLabel={NEW} disabled={!allowed || starting} onPress={() => {
      if (!choosing) void store.getState().refreshProjects()
      setChoosing(!choosing)
    }} /></View>
    {allowed && choosing && <View className="gap-2">
      <Text accessibilityRole="header" className="font-medium text-foreground">Choose a directory</Text>
      {directories.map(cwd => <Pressable key={cwd} accessibilityRole="button" disabled={starting || refreshing} onPress={() => void start(cwd)} className="min-h-11 justify-center rounded-md border border-border px-3 disabled:opacity-50">
        <Text className="text-foreground">{cwd}</Text>
      </Pressable>)}
      {directories.length === 0 && <Text className="text-muted-foreground">{projectsError ?? (projects === null ? "Loading directories…" : "No known directories.")}</Text>}
    </View>}
    {!allowed && <Text className="text-muted-foreground">{refusal ?? "The server is offline."}</Text>}
    {error && <Text accessibilityRole="alert" className="text-destructive">{error}</Text>}
    {allowed && !error && !refreshing && terminals.length === 0 && <Text className="text-muted-foreground">No terminals on this machine.</Text>}
    {terminals.map(terminal => <TerminalRow key={terminal.id} terminal={terminal} disabled={!allowed} end={() => void end(terminal.id)} />)}
  </ScrollView>
}

function Terminals() {
  const remotes = useApp(useShallow(remoteMachines))
  const [chosen, setNode] = useState<NodeId>(SELF_NODE)
  const machine = remotes.find(remote => remote.id === chosen)
  const node = machine?.id ?? SELF_NODE
  return <MachineTerminals key={node} machine={machine}>
    {remotes.length > 0 && <View className="gap-2">
      <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">Machine</Text>
      {[{ id: SELF_NODE, label: "This machine" }, ...remotes].map(option => <Pressable key={option.id} accessibilityRole="radio" accessibilityState={{ selected: node === option.id }}
        onPress={() => setNode(option.id)} className={`min-h-11 justify-center rounded-md border px-3 ${node === option.id ? "border-primary bg-accent" : "border-border"}`}>
        <Text className="text-foreground">{option.label}</Text>
      </Pressable>)}
    </View>}
  </MachineTerminals>
}

export default function TerminalsScreen() {
  return <ServerScreen>{() => <Terminals />}</ServerScreen>
}
