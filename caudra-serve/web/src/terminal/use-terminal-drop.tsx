import { useContext } from "react"
import { toast } from "sonner"

import { nodeOf, type NodeId } from "@/lib/node"
import { StoreContext, useApp, type AppState } from "@/store"
import { terminalKey } from "@/store/terminals"
import { hostedWorkbench } from "#web/workbench/editors"
import { useRevealFolder } from "#web/workbench/open"
import { keyOf, workbenchClientIn, worktreeAt, worktreeRefOf } from "#web/workbench/use-worktree"
import { DropOverlay, useFilesOver } from "#web/workbench/uploads/drop-zone"
import { placeOf, useUploadFlow } from "#web/workbench/uploads/flow"
import { droppedItems, fromDrop, inside, joined, relativeTo } from "#web/workbench/uploads/items"
import { shellQuoted } from "./drop"

const DROP_TITLE = "Drop to upload here"
export const NO_COMPUTER_DROPS = "Files can't be dropped into a computer's terminal."
const outsideProjects = (directory: string) => `${directory} is outside every listed project, so files dropped on this terminal have nowhere to go.`

/** The directory terminal `id` last said it is in, else the one it started in. */
function directoryOf(state: AppState, id: number, node: NodeId): string | null {
  return state.terminalStatus[terminalKey(id, node)]?.cwd ?? state.terminals.find(terminal => terminal.id === id && nodeOf(terminal) === node)?.cwd ?? null
}

/** The listed worktree and the directory in it that files dropped on terminal `id` go to. */
function placeOfTerminal(state: AppState, id: number, node: NodeId) {
  const directory = directoryOf(state, id, node)
  return { directory, tree: directory === null ? null : worktreeAt(state, node, directory) }
}

/** Files dropped on terminal `id`'s `screen` upload to the directory it is in, when a listed
 * worktree holds it, and once there their paths are typed at the prompt with `type`. A terminal
 * inside a computer turns drops away, as its directory is in the computer, still taking them so the
 * browser does not open the files in place of the page.
 * Answers what the terminal renders. */
export function useTerminalDrop(screen: HTMLElement | null, id: number, node: NodeId, type: (text: string) => void) {
  const store = useContext(StoreContext)!
  const inComputer = useApp(state => state.terminals.some(terminal => terminal.id === id && nodeOf(terminal) === node && terminal.computer !== undefined))
  const revealFolder = useRevealFolder()
  const flow = useUploadFlow()
  const dropped = async (transfer: DataTransfer) => {
    if (inComputer) {
      toast.error(NO_COMPUTER_DROPS)
      return
    }
    const set = await fromDrop("", transfer)
    const state = store.getState()
    const { directory, tree } = placeOfTerminal(state, id, node)
    if (directory === null) return
    if (tree === null) {
      toast.error(outsideProjects(directory))
      return
    }
    const folder = relativeTo(tree.root, directory)
    const typed = new Set<string>()
    await flow.upload({
      client: workbenchClientIn(state, tree),
      place: placeOf(tree.root),
      settle: paths => hostedWorkbench(keyOf(tree))?.workbench.settle(paths) ?? Promise.resolve(),
      reveal: path => revealFolder(worktreeRefOf(tree), path),
      finished: paths => {
        const fresh = droppedItems(folder, paths).filter(path => !typed.has(path))
        for (const path of fresh) typed.add(path)
        if (fresh.length > 0) type(`${fresh.map(path => shellQuoted(joined(tree.root, path))).join(" ")} `)
      },
    }, folder, inside(folder, set))
  }
  const box = useFilesOver(screen, transfer => { void dropped(transfer) })
  const shown = box && !inComputer && placeOfTerminal(store.getState(), id, node)
  return <>
    {box && shown && shown.directory !== null && <DropOverlay box={box} title={DROP_TITLE}
      detail={shown.tree ? `Files upload to ${shown.directory}, and their paths are typed at the prompt.` : outsideProjects(shown.directory)} />}
    {flow.parts}
  </>
}
