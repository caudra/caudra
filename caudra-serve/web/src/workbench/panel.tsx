import { lazy, Suspense, useEffect, useState } from "react"

import { CLEARED_SEARCH_LINK, type SearchLink } from "@/lib/layout"
import { nodeOf } from "@/lib/node"
import { MachineName } from "@/nodes/machine"
import type { Worktree } from "@/projects/api"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { Changes } from "./changes"
import { EditorTabs } from "./editor-tabs"
import { fileLocation } from "./model"
import type { PickerKind } from "./picker"
import { FileTree } from "./tree"
import { useWorkbench } from "./use-workbench"
import { useWorkbenchClient, useWorktree } from "./use-worktree"
import "./workbench.css"

const Picker = lazy(() => import("./picker"))

function worktreeKey(tree: Worktree): string {
  return `${nodeOf(tree)}/${tree.instance ?? ""}/${tree.id}`
}

export default function WorkbenchPanel() {
  const worktree = useWorktree()
  const online = useApp(state => state.connection === "online")
  const projectsError = useApp(state => state.projectsError)
  const refreshProjects = useApp(state => state.refreshProjects)
  const [visited, setVisited] = useState<Worktree[]>([])
  useEffect(() => {
    if (worktree) setVisited(trees => trees.some(tree => worktreeKey(tree) === worktreeKey(worktree)) ? trees : [...trees, worktree])
  }, [worktree])
  return <div className="workbench flex min-h-0 flex-1 flex-col">
    {!online ? <p className="wb-empty">Sign in to open the workbench.</p> : !worktree && <div className="wb-empty space-y-3" data-testid="workbench-unavailable"><p>{projectsError ?? "Choose a session in a Git worktree to browse files and changes."}</p><button className="wb-action border" onClick={() => { void refreshProjects() }}>Refresh projects</button></div>}
    {visited.map(tree => {
      const active = online && worktree !== null && worktreeKey(tree) === worktreeKey(worktree)
      return <div key={worktreeKey(tree)} className={active ? "flex min-h-0 flex-1 flex-col" : "hidden"}><WorktreePanel worktree={tree} active={active} /></div>
    })}
  </div>
}

function WorktreePanel({ worktree, active }: { worktree: Worktree; active: boolean }) {
  const { panel, search, setPanel } = usePanel()
  const client = useWorkbenchClient(worktree.id, worktree.node, worktree.instance)
  const workbench = useWorkbench(client, active)
  const [file, setFile] = useState<{ path: string; line: number } | null>(() => {
    const path = Object.keys(workbench.documents).at(-1)
    return path ? { path, line: 1 } : null
  })
  const [browse, setBrowse] = useState(file === null)
  const [picker, setPicker] = useState<{ kind: PickerKind; link?: SearchLink } | null>(null)
  useEffect(() => {
    if (!active || panel !== "files" || search.search === undefined) return
    setPicker({ kind: "search", link: search })
    setPanel("files", CLEARED_SEARCH_LINK)
  }, [active, panel, search.search])
  useEffect(() => {
    if (!active || panel !== "files" || !search.file) return
    const location = fileLocation(search.file)
    workbench.open(location.path)
    setFile(location)
    setBrowse(false)
  }, [active, panel, search.file, workbench.open])
  const select = (path: string | null) => {
    setFile(path ? { path, line: 1 } : null)
    setBrowse(path === null)
    setPanel("files", { file: path ? `${path}:1` : undefined })
  }
  return <>
    <div className="flex min-h-11 shrink-0 items-center border-b px-2">
      <span className="min-w-0 flex-1 truncate px-1 text-xs text-muted-foreground" title={worktree.root}>{worktree.root.split("/").at(-1)}</span>
      <MachineName node={nodeOf(worktree)} />
      <button className="wb-action" onClick={() => setPicker({ kind: "quick" })}>Quick open</button>
      <button className="wb-action" onClick={() => setPicker({ kind: "search" })}>Search</button>
    </div>
    {workbench.watch && <p role="status" className="shrink-0 px-3 py-2 text-xs text-muted-foreground">{workbench.watch}</p>}
    {workbench.backupFailed && <p role="alert" className="wb-error">Browser draft backup is unavailable. Save your edits before reloading or changing the window layout.</p>}
    {workbench.error && <div className="flex shrink-0 items-center border-b"><p role="alert" className="wb-error min-w-0 flex-1">{workbench.error}</p><button className="wb-action" onClick={() => { void workbench.refresh() }}>Retry</button></div>}
    <div className={panel === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"} data-testid="workbench-files">
      <div className={browse ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
        {file && <button className="wb-action border-b text-left" onClick={() => setBrowse(false)}>Back to {file.path.split("/").at(-1)}</button>}
        <FileTree workbench={workbench} client={client} open={select} />
      </div>
      <div className={!browse ? "flex min-h-0 flex-1 flex-col" : "hidden"}><EditorTabs workbench={workbench} client={client} path={file?.path ?? null} line={file?.line ?? 1} shown={active && panel === "files" && !browse} select={select} browse={() => setBrowse(true)} /></div>
    </div>
    <div className={panel === "changes" ? "flex min-h-0 flex-1 flex-col" : "hidden"}><Changes workbench={workbench} client={client} shown={active && panel === "changes"} /></div>
    {picker && <Suspense fallback={null}><Picker kind={picker.kind} link={picker.link} close={() => setPicker(null)} /></Suspense>}
  </>
}
