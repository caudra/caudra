import { useState } from "react"
import { toast } from "sonner"

import { worktreeKey } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { baseName, movedPath, within } from "@/lib/paths"
import { useApp } from "@/store"
import { dirty } from "@/workbench/model"
import { freeName, pathIn, planMoves, type Move, type MovedEntry } from "@/workbench/moves"
import { counted } from "#web/lib/clipboard"
import { undoToast } from "#web/lib/toast"
import { hostedWorkbench, type HostedWorkbench } from "./editors"
import { ConflictDialog, placeOf, type Conflict } from "./uploads/flow"
import { keyOf, worktreeRefOf } from "./use-worktree"

export const UNSAVED_MOVE = "Save or close unsaved tabs before moving or replacing their files."
export const COPYING = "Copying…"

type Failure = { move: Move; error: unknown }

const named = (moves: Move[]) => moves.length === 1 ? baseName(moves[0]!.from) : counted(moves.length, "item", "items")

/** Says which entries stayed where they were, and why. */
function reportFailures(failed: Failure[], copy: boolean) {
  if (failed.length === 0) return
  const verb = copy ? "copy" : "move"
  if (failed.length === 1) toast.error(`Could not ${verb} ${named([failed[0]!.move])}: ${errorMessage(failed[0]!.error)}`)
  else toast.error(`Could not ${verb} ${counted(failed.length, "item", "items")}`, {
    description: failed.map(({ move, error }) => `${baseName(move.from)}: ${errorMessage(error)}`).join("\n"),
    descriptionClassName: "whitespace-pre-line",
  })
}

/** Moves and copies entries of a worktree, whose open tabs follow what moves. `shown` gets the paths
 * where entries landed, once the tree lists them. `parts` holds the dialog that asks about entries in
 * the way, which the caller renders. */
export function useMoves(hosted: HostedWorkbench, shown: (paths: string[]) => void) {
  const { worktree, client } = hosted
  const key = keyOf(worktree)
  const place = placeOf(worktree.root)
  const moveFileTabs = useApp(state => state.moveFileTabs)
  const reconcile = useApp(state => state.reconcileCenterTabs)
  const [conflict, setConflict] = useState<Conflict | null>(null)
  /** The worktree's open files as they are now, for an Undo long after this render. */
  const current = () => (hostedWorkbench(key) ?? hosted).workbench
  const unsaved = (paths: string[]) => Object.values(current().documents).some(document => (dirty(document) || document.saving) && paths.some(path => within(path, document.path)))

  const carry = async ({ from, to, kind }: Move, copy: boolean, replace: boolean) => {
    await (copy ? client.copy(from, to, replace) : client.rename(from, to, replace))
    if (replace) reconcile(tab => tab.kind === "file" && worktreeKey(tab) === key && within(to, tab.path) && (tab.path !== to || kind === "directory"), [])
    if (copy) return
    moveFileTabs(worktreeRefOf(worktree), from, to)
    if (kind !== "directory") return
    const { expanded, setExpanded, loadChildren } = current()
    setExpanded(previous => new Set([...previous].map(path => movedPath(path, from, to))))
    for (const path of expanded) if (within(from, path)) void loadChildren(movedPath(path, from, to))
  }

  const settle = async (moves: Move[]) => {
    const changed = new Set(moves.flatMap(({ from, to }) => [from, to]))
    const { settle, refresh } = current()
    await Promise.all([settle(changed), refresh(changed)])
  }

  /** Runs `moves` in turn, going on past one that fails. */
  const run = async (moves: Move[], copy: boolean, replaces: (move: Move) => boolean) => {
    const done: Move[] = []
    const failed: Failure[] = []
    for (const move of moves) {
      try {
        await carry(move, copy, replaces(move))
        done.push(move)
      } catch (error) {
        failed.push({ move, error })
      }
    }
    await settle(moves)
    if (done.length > 0) shown(done.map(({ to }) => to))
    reportFailures(failed, copy)
    return done
  }

  const undo = (moves: Move[]) => async () => {
    if (unsaved(moves.map(({ to }) => to))) throw new Error(UNSAVED_MOVE)
    await run(moves.toReversed().map(({ from, to, kind }) => ({ from: to, to: from, kind })), false, () => false)
  }

  const move = async (moves: Move[], where: string, replaces: (move: Move) => boolean) => {
    const done = await run(moves, false, replaces)
    if (done.length > 0) undoToast(`Moved ${named(done)} to ${where}`, undo(done))
  }

  const copy = async (moves: Move[], where: string, replaces: (move: Move) => boolean) => {
    const id = toast.loading(COPYING)
    const done = await run(moves, true, replaces)
    if (done.length > 0) toast.success(`Copied ${named(done)} to ${where}`, { id })
    else toast.dismiss(id)
  }

  /** Moves `entries` into `folder`, or copies them, asking first when something there is in the way. */
  const transfer = async (entries: MovedEntry[], folder: string, copies: boolean) => {
    const planned = planMoves(entries, folder, copies)
    if (planned.length === 0) return
    if (!copies && unsaved(planned.map(({ from }) => from))) { toast.error(UNSAVED_MOVE); return }
    let names: Set<string>
    try { names = new Set((await client.tree(folder)).entries.map(entry => baseName(entry.path))) }
    catch (error) { toast.error(errorMessage(error)); return }
    const moves = planned.map(move => {
      if (move.to !== move.from) return move
      const name = freeName(baseName(move.from), move.kind === "directory", names)
      names.add(name)
      return { ...move, to: pathIn(folder, name) }
    })
    const clashing = moves.filter((move, index) => planned[index] === move && names.has(baseName(move.to)))
    /** The first entry of a name takes the place of what is there. A second one never replaces the first. */
    const replacing = new Set(clashing.filter((move, index) => clashing.findIndex(({ to }) => to === move.to) === index))
    const where = folder || place
    const start = (chosen: Move[]) => { if (chosen.length > 0) void (copies ? copy : move)(chosen, where, entry => replacing.has(entry)) }
    if (replacing.size === 0) { start(moves); return }
    const one = replacing.size === 1
    setConflict({
      where, kind: "item", existing: [...replacing].map(({ to }) => to),
      detail: `Replace ${one ? "it" : "them"} with what you ${copies ? "copy" : "move"}, or ${copies ? "copy" : "move"} only the others. ${one ? "The replaced item is" : "Replaced items are"} deleted permanently.`,
      go: replace => {
        if (!replace) start(moves.filter(entry => !clashing.includes(entry)))
        else if (unsaved([...replacing].map(({ to }) => to))) toast.error(UNSAVED_MOVE)
        else start(moves)
      },
    })
  }

  const rename = async ({ path: from, kind }: MovedEntry, to: string) => {
    const renamed = { from, to, kind }
    await carry(renamed, false, false)
    await settle([renamed])
    undoToast("Renamed", undo([renamed]))
  }

  return { transfer, rename, parts: conflict && <ConflictDialog conflict={conflict} close={() => setConflict(null)} /> }
}
