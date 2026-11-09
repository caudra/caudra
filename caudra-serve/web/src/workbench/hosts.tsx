import { useEffect, useMemo } from "react"
import { useShallow } from "zustand/react/shallow"

import { isWorktreeTab, worktreeKey, type WorktreeRef } from "@/center/model"
import type { Worktree } from "@/projects/api"
import { useApp } from "@/store"
import { publishWorkbench, retractWorkbench } from "./editors"
import { dirty } from "./model"
import { useWorkbench } from "./use-workbench"
import { findWorktree, keyOf, useWorkbenchClient, useWorktree, worktreeRefOf } from "./use-worktree"

/** Keeps the files of every worktree a tab shows open and watched, and of
 * the session's own worktree once `withCurrent`, for the tabs and panels
 * that show them. */
export default function WorkbenchHosts({ withCurrent }: { withCurrent: boolean }) {
  const current = useWorktree()
  const tabs = useApp(state => state.center.tabs)
  const refs = useMemo(() => {
    const needed = new Map<string, WorktreeRef>()
    if (withCurrent && current) needed.set(keyOf(current), worktreeRefOf(current))
    for (const tab of Object.values(tabs)) if (isWorktreeTab(tab)) needed.set(worktreeKey(tab), tab)
    return [...needed]
  }, [withCurrent, current, tabs])
  return refs.map(([key, ref]) => <WorkbenchHost key={key} hostKey={key} worktreeRef={ref} />)
}

function WorkbenchHost({ hostKey, worktreeRef }: { hostKey: string; worktreeRef: WorktreeRef }) {
  const worktree = useApp(state => findWorktree(state, worktreeRef))
  return worktree && <ListedHost hostKey={hostKey} worktree={worktree} />
}

function ListedHost({ hostKey, worktree }: { hostKey: string; worktree: Worktree }) {
  const online = useApp(state => state.connection === "online")
  const client = useWorkbenchClient(worktree.id, worktree.node, worktree.instance)
  const workbench = useWorkbench(hostKey, client, online)
  const paths = useApp(useShallow(state => Object.values(state.center.tabs).flatMap(tab => tab.kind === "file" && worktreeKey(tab) === hostKey ? [tab.path] : [])))
  const reconcile = useApp(state => state.reconcileCenterTabs)
  useEffect(() => {
    for (const path of paths) workbench.open(path)
    const shown = new Set(paths)
    const untabbed = Object.values(workbench.documents).filter(document => !shown.has(document.path))
    const kept = untabbed.filter(document => dirty(document) || document.saving)
    for (const document of untabbed) if (!kept.includes(document)) workbench.close(document.path)
    if (kept.length) reconcile(() => false, kept.map(document => ({ kind: "file", ...worktreeRefOf(worktree), path: document.path })))
  }, [paths, workbench.documents])
  useEffect(() => publishWorkbench(hostKey, { worktree, client, workbench }))
  useEffect(() => () => retractWorkbench(hostKey), [hostKey])
  return null
}
