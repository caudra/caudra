import { useEffect, useMemo } from "react"
import { useShallow } from "zustand/react/shallow"

import { isWorktreeTab, worktreeKey, type WorktreeRef } from "@/center/model"
import { usePageVisible } from "#web/hooks/use-page-visible"
import type { Worktree } from "@/projects/api"
import { useKept } from "@/lib/use-kept"
import { useApp } from "@/store"
import { useIntelHost } from "#web/intel/host"
import { publishWorkbench, retractWorkbench } from "./editors"
import { dirty } from "@/workbench/model"
import { useWorkbench } from "./use-workbench"
import { caudraMountsOf, findWorktree, keptCheckout, keyOf, useWorkbenchClient, useWorktree, worktreeRefOf } from "./use-worktree"

/** Where the page shows worktree files: the Files or Changes panel, for the
 * session's own worktree, the Files panel's Caudra view, for its Caudra
 * directories, and the center tabs. */
export type WorkbenchSurfaces = { panel: boolean; caudra: boolean; center: boolean }

type HostProps = { hostKey: string; surfaces: WorkbenchSurfaces; inPanel: boolean }

/** Keeps the files of every worktree a tab shows open, and of the session's
 * own worktree and its Caudra directories once `withCurrent`, for the tabs
 * and panels that show them. Each is watched only while the page shows it. */
export default function WorkbenchHosts({ withCurrent, surfaces }: { withCurrent: boolean; surfaces: WorkbenchSurfaces }) {
  const current = useWorktree()
  const tabs = useApp(state => state.center.tabs)
  const currentKey = withCurrent && current ? keyOf(current) : null
  const mounts = useApp(useShallow(state => withCurrent && current ? caudraMountsOf(state, current) : []))
  const refs = useMemo(() => {
    const needed = new Map<string, WorktreeRef>()
    if (currentKey && current) needed.set(currentKey, worktreeRefOf(current))
    for (const mount of mounts) needed.set(keyOf(mount), worktreeRefOf(mount))
    for (const tab of Object.values(tabs)) if (isWorktreeTab(tab)) needed.set(worktreeKey(tab), tab)
    return [...needed]
  }, [currentKey, current, mounts, tabs])
  const mountKeys = new Set(mounts.map(keyOf))
  const inPanel = (key: string) => key === currentKey ? surfaces.panel : mountKeys.has(key) && surfaces.caudra
  return refs.map(([key, ref]) => <WorkbenchHost key={key} hostKey={key} worktreeRef={ref} surfaces={surfaces} inPanel={inPanel(key)} />)
}

function WorkbenchHost({ worktreeRef, ...props }: HostProps & { worktreeRef: WorktreeRef }) {
  const worktree = useApp(useKept(state => findWorktree(state, worktreeRef), keptCheckout))
  return worktree && <ListedHost {...props} worktree={worktree} />
}

function ListedHost({ hostKey, surfaces, inPanel, worktree }: HostProps & { worktree: Worktree }) {
  const online = useApp(state => state.connection === "online")
  const tabShown = useApp(state => surfaces.center && Object.values(state.center.groups).some(group => {
    const tab = state.center.tabs[group.active]
    return tab !== undefined && isWorktreeTab(tab) && worktreeKey(tab) === hostKey
  }))
  const visible = usePageVisible()
  const client = useWorkbenchClient(worktree.id, worktree.node, worktree.instance)
  const workbench = useWorkbench(hostKey, client, online && visible && (inPanel || tabShown), !worktree.folder)
  useIntelHost(hostKey, client, workbench.documents, online)
  const paths = useApp(useShallow(state => Object.values(state.center.tabs).flatMap(tab => (tab.kind === "file" || tab.kind === "merge" || (tab.kind === "diff" && tab.target === "working")) && worktreeKey(tab) === hostKey ? [tab.path] : [])))
  const reconcile = useApp(state => state.reconcileCenterTabs)
  useEffect(() => {
    for (const path of paths) workbench.open(path)
    const shown = new Set(paths)
    const untabbed = Object.values(workbench.documents).filter(document => !shown.has(document.path))
    const kept = untabbed.filter(document => dirty(document) || document.saving)
    for (const document of untabbed) if (!kept.includes(document)) workbench.close(document.path)
    if (kept.length) reconcile(() => false, kept.map(document => ({ kind: "file", ...worktreeRefOf(worktree), path: document.path })))
  }, [paths, workbench.documents])
  const hosted = useMemo(() => ({ worktree, client, workbench }), [worktree, client, workbench])
  useEffect(() => publishWorkbench(hostKey, hosted), [hostKey, hosted])
  useEffect(() => () => retractWorkbench(hostKey), [hostKey])
  return null
}
