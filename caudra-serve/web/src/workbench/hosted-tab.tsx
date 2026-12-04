import type { ReactNode } from "react"

import { worktreeKey, type TabId, type WorktreeTab } from "@/center/model"
import { nodeOf } from "@/lib/node"
import { isSignedIn } from "#web/lib/server-status"
import { useApp } from "@/store"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { caudraKind, findWorktree, isLoose } from "./use-worktree"
import { READ_ONLY_KIND } from "@/workbench/schema"
import "./workbench.css"

export const WORKTREE_UNLISTED = "This worktree is not listed. Its machine may be offline, or the worktree was removed."
export const LOOSE_TEXT = "Outside your projects. Opened from a terminal, which can read any file you can."
export const LOOSE_UNSERVED = "The server no longer serves this folder. It restarted or turned terminals off. Open the file again from a terminal."
export const ADD_AS_PROJECT = "Add as project"
export const DOWNLOAD_AS_IS = "A download of the project's built-in browser, which Caudra keeps unchanged. To edit it, choose Save to project in the browser's downloads list and edit the copy."
export const CONFIG_AS_TYPED = "Caudra's own config. Saving writes the file exactly as typed. Caudra checks and upgrades it only when it next reads it."

/** A file or diff tab's body once its worktree's host has its files, or why it has not. */
export function HostedTab({ id, tab, children }: { id: TabId; tab: WorktreeTab; children: (hosted: HostedWorkbench) => ReactNode }) {
  const online = useApp(state => state.connection === "online")
  const signedIn = useApp(isSignedIn)
  const hosted = useHostedWorkbench(worktreeKey(tab))
  const listed = useApp(state => findWorktree(state, tab) !== null)
  const loose = useApp(state => isLoose(state, tab))
  const kind = useApp(state => caudraKind(state, tab))
  const drop = useApp(state => state.dropCenterTab)
  return <div className="workbench flex min-h-0 min-w-0 flex-1 flex-col">
    {online && loose && <LooseBanner tab={tab} unserved={hosted?.workbench.unserved ?? false} />}
    {kind === "config" && <p role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="config-banner">{CONFIG_AS_TYPED}</p>}
    {kind === READ_ONLY_KIND && <p role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="download-banner">{DOWNLOAD_AS_IS}</p>}
    {!signedIn ? <p className="wb-empty">Sign in to open files.</p>
      : hosted ? children(hosted)
      : listed ? <p className="wb-empty">Loading files…</p>
      : <div className="wb-empty space-y-3"><p>{WORKTREE_UNLISTED}</p><button className="wb-action border" onClick={() => drop(id)}>Close tab</button></div>}
  </div>
}

/** Says the tab shows a file outside every project, which only terminals reach. */
function LooseBanner({ tab, unserved }: { tab: WorktreeTab; unserved: boolean }) {
  const root = useApp(state => findWorktree(state, tab)?.root)
  const addProject = useApp(state => state.addProject)
  return <div role="status" className="flex shrink-0 flex-wrap items-center gap-2 border-b bg-muted px-3 py-2 text-xs" data-testid="loose-banner">
    <p className="min-w-0 flex-1">{unserved ? LOOSE_UNSERVED : LOOSE_TEXT}</p>
    {!unserved && root !== undefined && <button className="wb-action border" onClick={() => void addProject(root, nodeOf(tab))}>{ADD_AS_PROJECT}</button>}
  </div>
}
