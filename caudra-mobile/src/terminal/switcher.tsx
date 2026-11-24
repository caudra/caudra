import { useContext, useEffect, useState } from "react"
import type { ColorValue } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { newTerminalRefusal, remoteMachines, shownTerminals, StoreContext, terminalKey, useApp } from "@/store"
import { terminalLabel, type TerminalInfo } from "@/terminal/api"
import { terminalHref, TERMINALS_ROUTE } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { THIS_MACHINE } from "~/sessions/new-session"
import { TerminalStatePill, terminalMeta } from "~/terminal/rows"
import { ActionMenu, type MenuAction } from "~/ui/action-menu"
import { HeaderTitleButton } from "~/ui/header-title-button"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const SWITCH_TERMINAL = "Switch terminal"
export const NEW_TERMINAL = "New terminal"
export const ALL_TERMINALS = "All terminals"
const ONLINE = "online"
const MACHINE_SEPARATOR = " · "

/** The terminal a screen shows, and its check that the screen still shows after an await. */
type Shown = { node: NodeId; id: number; current: () => () => boolean }

function isShown(terminal: TerminalInfo, { node, id }: Pick<Shown, "node" | "id">): boolean {
  return terminal.id === id && nodeOf(terminal) === node
}

function TerminalMenu({ node, id, starting, onNew, onClose }: Omit<Shown, "current"> & { starting: boolean; onNew: (cwd: string) => void; onClose: () => void }) {
  const terminals = useApp(useShallow(shownTerminals))
  const remotes = useApp(useShallow(remoteMachines))
  const cwd = useApp((state) => state.terminalStatus[terminalKey(id, node)]?.cwd ?? state.terminals.find((terminal) => isShown(terminal, { node, id }))?.cwd ?? null)
  const allowed = useApp((state) => state.connection === ONLINE && newTerminalRefusal(state, node) === null)
  const refreshTerminals = useApp((state) => state.refreshTerminals)

  useEffect(() => {
    refreshTerminals().catch((error: unknown) => console.debug("Caudra could not list the linked machines' terminals", error))
  }, [refreshTerminals])

  function machine(terminal: TerminalInfo): string | undefined {
    const terminalNode = nodeOf(terminal)
    return terminalNode === SELF_NODE ? THIS_MACHINE : remotes.find((remote) => remote.id === terminalNode)?.label
  }

  const actions: MenuAction[] = [
    ...terminals.map((terminal) => {
      const here = isShown(terminal, { node, id })
      return {
        testID: `switch-terminal-${terminalKey(terminal.id, nodeOf(terminal))}`,
        icon: icons.terminal,
        title: terminalLabel(terminal),
        pills: <TerminalStatePill terminal={terminal} />,
        meta: remotes.length > 0 ? [machine(terminal), terminalMeta(terminal)].filter(Boolean).join(MACHINE_SEPARATOR) : terminalMeta(terminal),
        selected: here,
        onPress: () => {
          if (!here) router.replace(terminalHref(nodeOf(terminal), terminal.id))
        },
      }
    }),
    { testID: "switch-terminal-new", icon: icons.add, title: NEW_TERMINAL, meta: cwd ?? undefined, disabled: !allowed || starting || cwd === null, onPress: () => {
      if (cwd !== null) onNew(cwd)
    } },
    { testID: "switch-terminal-all", icon: icons.forward, title: ALL_TERMINALS, onPress: () => router.dismissTo(TERMINALS_ROUTE) },
  ]
  return <ActionMenu title={SWITCH_TERMINAL} visible testID="switch-terminal-menu" onClose={onClose} actions={actions} />
}

/**
 * The menu that switches the screen to another of the server's terminals in place, so Back still leaves where it did.
 * Its New terminal starts a login shell where the shown one is now, on the same machine.
 */
function useTerminalMenu({ node, id, current }: Shown) {
  const store = useContext(StoreContext)
  const [choosing, setChoosing] = useState(false)
  const [starting, setStarting] = useState(false)

  async function start(cwd: string) {
    if (store === null) return
    const still = current()
    setStarting(true)
    let started
    try {
      started = await store.getState().openTerminal(cwd, undefined, node)
    } finally {
      setStarting(false)
    }
    if (!still()) return
    if (typeof started === "string") nativeNotifier.error(started)
    else router.replace(terminalHref(node, started.id))
  }

  return {
    show: () => setChoosing(true),
    menu: choosing && <TerminalMenu node={node} id={id} starting={starting} onNew={(cwd) => void start(cwd)} onClose={() => setChoosing(false)} />,
  }
}

/** The terminal screen's title, which opens the terminals to switch to. */
export function TerminalTitle({ title, tint, ...shown }: Shown & { title: string | undefined; tint: ColorValue | undefined }) {
  const { show, menu } = useTerminalMenu(shown)
  return <>
    <HeaderTitleButton testID="terminal-switcher" title={title} label={SWITCH_TERMINAL} tint={tint} onPress={show} />
    {menu}
  </>
}

/** The same menu's button, which a full screen shows in place of the hidden title. */
export function SwitchTerminalButton(shown: Shown) {
  const { show, menu } = useTerminalMenu(shown)
  return <>
    <IconButton testID="full-screen-switch-terminal" icon={icons.terminal} label={SWITCH_TERMINAL} onPress={show} />
    {menu}
  </>
}
