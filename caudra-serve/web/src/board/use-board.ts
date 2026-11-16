import { useCallback, useEffect, useState } from "react"
import { toast } from "sonner"

import { nodeOf, type NodeId } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { projectsOf, useApp } from "@/store"
import { boardKey } from "@/store/status"
import { errorMessage, selectedWorktree } from "@/workbench/model"
import type { Board, BoardApi, NamedCards } from "./api"

/** `next`, unless `current` is the same board at a later clock. A board's
 * clock only moves forward, so a reply that left before a later one landed
 * never undoes it. */
function newer(current: Board | null, next: Board): Board {
  return current !== null && current.repository === next.repository && current.clock > next.clock ? current : next
}

/** The board `api` serves, read again as the event stream says it changed
 * and each time the stream comes back. */
export function useBoard(api: BoardApi, node: NodeId) {
  const [board, setBoard] = useState<Board | null>(null)
  const [error, setError] = useState<string | null>(null)
  const live = useApp(state => state.statusLive)
  const told = useApp(state => board === null ? undefined : state.boardClocks[boardKey(node, board.repository)])
  const apply = useCallback((next: Board) => setBoard(current => newer(current, next)), [])
  const load = useCallback(() => api.board().then(next => { apply(next); setError(null) }, (failure: unknown) => setError(errorMessage(failure))), [api, apply])
  const behind = told !== undefined && board !== null && told > board.clock
  useEffect(() => { void load() }, [load, live])
  useEffect(() => { if (behind) void load() }, [load, behind])
  /** Shows `expected` until `run` answers the board; a refusal says why and reads the board again. */
  const change = useCallback(async (run: () => Promise<Board>, expected?: Board) => {
    if (expected) setBoard(expected)
    try {
      apply(await run())
      return true
    } catch (failure) {
      toast.error(errorMessage(failure))
      void load()
      return false
    }
  }, [apply, load])
  return { board, error, apply, change }
}

/** The cards `read` names on the board of a worktree on `node`, read again
 * as that board's clock moves past the one they were read at. Null until read,
 * and while reading fails. */
export function useNamedCards(read: () => Promise<NamedCards>, node: NodeId): NamedCards | null {
  const [named, setNamed] = useState<NamedCards | null>(null)
  const live = useApp(state => state.statusLive)
  const told = useApp(state => named === null ? undefined : state.boardClocks[boardKey(node, named.repository)])
  const behind = told !== undefined && named !== null && told > named.clock
  const load = useCallback(() => read().then(setNamed, (failure: unknown) => {
    setNamed(null)
    console.debug("Caudra did not read the cards linked here", failure)
  }), [read])
  useEffect(() => { void load() }, [load, live])
  useEffect(() => { if (behind) void load() }, [load, behind])
  return named
}

/** The worktree a listed session works in, whose board it can be linked to a card of. */
export function useSessionWorktree(session: { id: string; cwd: string; node?: NodeId; instance?: string }): Worktree | null {
  return useApp(state => selectedWorktree(projectsOf(state, nodeOf(session)), session.id, session.cwd, session.instance))
}
