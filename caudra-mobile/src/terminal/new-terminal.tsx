import { useContext, useEffect, useState } from "react"
import { Text, View } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import { newTerminalRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { terminalHref } from "~/navigation/routes"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { useServerName } from "~/servers/use-server-name"
import { shellDirectories } from "~/terminal/pick"
import { NEW_TERMINAL } from "~/terminal/switcher"
import { ChoiceChips } from "~/ui/choice-chips"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"

export const OFFLINE = "The server is offline."
const MACHINE = "Machine"
const CHOOSE_DIRECTORY = "Choose a directory"
const LOADING_DIRECTORIES = "Loading directories…"
const NO_DIRECTORIES = "No known directories."

/**
 * Starts a login shell on `node` and opens it. `then` hears why none started, or null once it opens, and only while
 * `current` still holds.
 */
export function useStartTerminal(node: NodeId, current: () => () => boolean) {
  const store = useContext(StoreContext)!
  const [starting, setStarting] = useState(false)

  async function start(cwd: string, then: (refusal: string | null) => void) {
    const still = current()
    setStarting(true)
    try {
      const started = await store.getState().openTerminal(cwd, undefined, node)
      if (!still()) return
      if (typeof started === "string") return then(started)
      then(null)
      router.push(terminalHref(node, started.id))
    } finally {
      setStarting(false)
    }
  }

  return { starting, start }
}

/** The machine chips, shown once the server links other machines. */
export function MachineChoice({ remotes, chosen, onChoose }: { remotes: LinkedNode[]; chosen: NodeId; onChoose: (node: NodeId) => void }) {
  const serverName = useServerName()
  if (remotes.length === 0) return null
  return (
    <View className="gap-2">
      <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">
        {MACHINE}
      </Text>
      <ChoiceChips
        label={MACHINE}
        options={[{ value: SELF_NODE, label: serverName }, ...remotes.map((remote) => ({ value: remote.id, label: remote.label }))]}
        chosen={chosen}
        onChoose={onChoose}
      />
    </View>
  )
}

/** The directories a new shell on `node` may start in. */
export function DirectoryChoice({ node, instances, disabled, onChoose }: { node: NodeId; instances?: NodeInstance[]; disabled: boolean; onChoose: (cwd: string) => void }) {
  const projects = useApp((state) => projectsOf(state, node))
  const projectsError = useApp((state) => state.projectsError)
  const directories = shellDirectories(projects, instances)
  return (
    <View className="gap-2">
      <Text accessibilityRole="header" className="font-medium text-foreground">
        {CHOOSE_DIRECTORY}
      </Text>
      {directories.map((cwd) => (
        <ListRow key={cwd} testID="shell-directory" icon={icons.folder} title={cwd} disabled={disabled} onPress={() => onChoose(cwd)} />
      ))}
      {directories.length === 0 && (
        <Text className="text-muted-foreground">{projectsError ?? (projects === null ? LOADING_DIRECTORIES : NO_DIRECTORIES)}</Text>
      )}
    </View>
  )
}

/** A sheet that starts a login shell in a directory of the chosen machine and opens it. */
export function NewTerminalSheet({ onClose }: { onClose: () => void }) {
  const remotes = useApp(useShallow(remoteMachines))
  const [chosen, setChosen] = useState<NodeId>(SELF_NODE)
  const machine = remotes.find((remote) => remote.id === chosen)
  const node = machine?.id ?? SELF_NODE
  const online = useApp((state) => state.connection === "online")
  const refusal = useApp((state) => newTerminalRefusal(state, node))
  const refreshNodes = useApp((state) => state.refreshNodes)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const { starting, start } = useStartTerminal(node, useCurrentCheck(true, node))
  const [error, setError] = useState<string | null>(null)
  const allowed = online && refusal === null

  useEffect(() => {
    if (!online) return
    void refreshNodes()
    void refreshProjects()
  }, [online, refreshNodes, refreshProjects])

  function choose(cwd: string) {
    setError(null)
    void start(cwd, (refused) => (refused === null ? onClose() : setError(refused)))
  }

  return (
    <BottomSheet testID="new-terminal-sheet" visible onClose={onClose} header={<SheetTitle icon={icons.terminal}>{NEW_TERMINAL}</SheetTitle>}>
      <MachineChoice remotes={remotes} chosen={node} onChoose={(picked) => {
        setError(null)
        setChosen(picked)
      }} />
      {allowed ? <DirectoryChoice node={node} instances={machine?.instances} disabled={starting} onChoose={choose} /> : <Notice tone="warning" text={refusal ?? OFFLINE} />}
      {error && <Notice testID="new-terminal-error" tone="danger" text={error} />}
    </BottomSheet>
  )
}
