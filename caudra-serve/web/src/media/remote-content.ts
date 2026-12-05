import { useEffect, useRef, useState } from "react"

import type { RemoteContent as ReportedRemote } from "@/media/schema"
import { mediaError } from "./client"
import { forgetRemote, rememberRemote, remembersRemote, type PageFile, type RemoteChoice } from "./page-client"

/** The file whose remote content a person allows or blocks. */
export type RemoteTarget = Pick<PageFile, "worktree" | "path">
export type RemoteContentState = {
  /** Whether the view may load remote content. */
  allowed: boolean
  /** Whether the node remembers to load remote content for the file. */
  remembered: boolean
  /** What a page minted now asks of the node. */
  choice: RemoteChoice
  /** Counts the person's choices, so a page mints again after each. */
  version: number
  busy: boolean
  error: string | null
  loadOnce: () => void
  always: () => void
  block: () => void
}

function targetKey(target: RemoteTarget | null): string {
  return target ? `${target.worktree.base}\n${target.worktree.instance ?? ""}\n${target.path}` : ""
}

/** Whether the file `target` names may load remote content, and the person's choices about it.
 * A page passes what the node `reported` when it minted the page (null until it has), and the hook
 * reads nothing; without `reported` the hook asks the node what it remembers. */
export function useRemoteContent(target: RemoteTarget | null, reported?: ReportedRemote | null): RemoteContentState {
  const key = targetKey(target)
  const [shown, setShown] = useState({ key, once: false, fetched: null as boolean | null, version: 0 })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const current = shown.key === key ? shown : { key, once: false, fetched: null, version: shown.version }
  const asks = reported === undefined
  const latest = useRef(target)
  latest.current = target
  useEffect(() => {
    const shownTarget = latest.current
    if (!shownTarget || !asks) return
    const controller = new AbortController()
    void remembersRemote(shownTarget, controller.signal).then(
      (remembered) => {
        if (!controller.signal.aborted) setShown((state) => ({ ...state, key, once: state.key === key && state.once, fetched: remembered }))
      },
      () => {}
    )
    return () => controller.abort()
  }, [key, asks])
  const remembered = asks ? current.fetched === true : reported?.remembered === true
  const allowed = asks ? current.once || remembered : reported?.allowed === true
  const choose = (change: { once: boolean; fetched?: boolean }) =>
    setShown((state) => ({ key, once: change.once, fetched: change.fetched ?? (state.key === key ? state.fetched : null), version: state.version + 1 }))
  const run = (action: (file: RemoteTarget) => Promise<void>, fetched: boolean) => {
    if (!target) return
    setBusy(true)
    setError(null)
    action(target)
      .then(() => choose({ once: false, fetched }))
      .catch((failure: unknown) => setError(mediaError(failure)))
      .finally(() => setBusy(false))
  }
  return {
    allowed,
    remembered,
    choice: current.once ? "once" : "default",
    version: current.version,
    busy,
    error,
    loadOnce: () => choose({ once: true }),
    always: () => run(rememberRemote, true),
    block: () => run(async (file) => (remembered ? forgetRemote(file) : undefined), false)
  }
}
