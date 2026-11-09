import type { ReactNode } from "react"

import { worktreeKey, type TabId, type WorktreeTab } from "@/center/model"
import { useApp } from "@/store"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { findWorktree } from "./use-worktree"
import "./workbench.css"

export const WORKTREE_UNLISTED = "This worktree is not listed. Its machine may be offline, or the worktree was removed."

/** A file or diff tab's body once its worktree's host has its files, or why it has not. */
export function HostedTab({ id, tab, children }: { id: TabId; tab: WorktreeTab; children: (hosted: HostedWorkbench) => ReactNode }) {
  const online = useApp(state => state.connection === "online")
  const hosted = useHostedWorkbench(worktreeKey(tab))
  const listed = useApp(state => findWorktree(state, tab) !== null)
  const drop = useApp(state => state.dropCenterTab)
  return <div className="workbench flex min-h-0 min-w-0 flex-1 flex-col">
    {!online ? <p className="wb-empty">Sign in to open files.</p>
      : hosted ? children(hosted)
      : listed ? <p className="wb-empty">Loading files…</p>
      : <div className="wb-empty space-y-3"><p>{WORKTREE_UNLISTED}</p><button className="wb-action border" onClick={() => drop(id)}>Close tab</button></div>}
  </div>
}
