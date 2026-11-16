import { useCallback, useEffect, useState } from "react"
import { toast } from "sonner"

import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { boardKey } from "@/store/status"
import { errorMessage } from "@/workbench/model"
import type { Board, BoardApi } from "./api"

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
