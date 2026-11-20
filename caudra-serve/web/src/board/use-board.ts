import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { nodeOf, type NodeId } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { projectsOf, useApp } from "@/store"
import { SESSIONS_SETTLE_MS } from "@/store/sessions"
import { boardKey } from "@/store/status"
import { errorMessage } from "@/lib/error-message"
import { shared } from "@/lib/share"
import { selectedWorktree } from "@/workbench/model"
import type { Board, BoardApi, NamedCards } from "@/board/api"
import { readAgain } from "./model"

/** What the page read of a board, at the clock the board had then. */
type Clocked = { repository: string; clock: number }

/** `next`, unless `current` is the same board at a later clock. A board's
 * clock only moves forward, so a reply that left before a later one landed
 * never undoes it. */
function newer<T extends Clocked>(current: T | null, next: T): T {
  return current !== null && current.repository === next.repository && current.clock > next.clock ? current : next
}

/** A count that moves once a burst of session changes `node` told of has
 * settled, as the session list waits for one. */
export function useSettledSessions(node: NodeId): number {
  const told = useApp(state => state.sessionClocks[node])
  const first = useRef(told)
  const [settled, setSettled] = useState(0)
  useEffect(() => {
    if (told === first.current) return
    const timer = setTimeout(() => setSettled(count => count + 1), SESSIONS_SETTLE_MS)
    return () => clearTimeout(timer)
  }, [told])
  return settled
}

/** What `read` answers of a board on `node`, read again as the event stream
 * tells of a later clock, as the node's sessions change, and each time the
 * stream comes back. */
function useClockedRead<T extends Clocked>(read: () => Promise<T>, node: NodeId) {
  const [value, setValue] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const shown = useRef<T | null>(null)
  const reading = useRef(0)
  const failures = useRef(0)
  const live = useApp(state => state.statusLive)
  const sessions = useSettledSessions(node)
  const told = useApp(state => value === null ? undefined : state.boardClocks[boardKey(node, value.repository)])
  const toldNow = useRef(told)
  const shownError = useRef<string | null>(null)
  const apply = useCallback((next: T) => {
    const kept = shared(shown.current, newer(shown.current, next))
    if (kept === shown.current) return
    shown.current = kept
    setValue(kept)
  }, [])
  const showError = useCallback((message: string | null) => {
    if (message === shownError.current) return
    shownError.current = message
    setError(message)
  }, [])
  const load = useCallback(async () => {
    reading.current++
    try {
      apply(await read())
      showError(null)
      failures.current = 0
    } catch (failure) {
      showError(errorMessage(failure))
      failures.current++
    } finally {
      reading.current--
    }
    if (readAgain(toldNow.current, shown.current?.clock, reading.current > 0, failures.current)) void load()
  }, [read, apply, showError])
  useEffect(() => { void load() }, [load, live, sessions])
  useEffect(() => {
    toldNow.current = told
    failures.current = 0
    if (readAgain(told, shown.current?.clock, reading.current > 0, failures.current)) void load()
  }, [load, told])
  return { value, error, apply, load }
}

/** The board `api` serves on `node`. */
export function useBoard(api: BoardApi, node: NodeId) {
  const { value: board, error, apply, load } = useClockedRead(api.board, node)
  /** Shows `expected` until `run` answers the board; a refusal says why and reads the board again. */
  const change = useCallback(async (run: () => Promise<Board>, expected?: Board) => {
    if (expected) apply(expected)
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

/** The cards `read` names on the board of a worktree on `node`. Null until
 * read, and while reading fails. */
export function useNamedCards(read: () => Promise<NamedCards>, node: NodeId): NamedCards | null {
  const { value, error } = useClockedRead(read, node)
  return error === null ? value : null
}

/** The worktree a listed session works in, whose board it can be linked to a card of. */
export function useSessionWorktree(session: { id: string; cwd: string; node?: NodeId; instance?: string }): Worktree | null {
  return useApp(state => selectedWorktree(projectsOf(state, nodeOf(session)), session.id, session.cwd, session.instance))
}
