import { useCallback, useEffect, useMemo, useRef, useState } from "react"

import { useLiveStructure } from "#web/diff/live"
import type { HunkRef } from "#web/diff/model"
import type { FileChanges } from "./change-gutter"
import { useFileDiff } from "./diff-body"
import type { ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { UNSAVED_HUNK, useHunkActions } from "./hunk-actions"
import { dirty } from "@/workbench/model"

const UPDATING_CHANGES = "Waiting for the saved changes."

type Options = Pick<HostedWorkbench, "client" | "workbench"> & {
  path: string
  report: (error: string | null) => void
  confirm: (dialog: ActionDialog) => void
}

export function useFileChanges({ path, client, workbench, report, confirm }: Options): FileChanges | undefined {
  const document = Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const edited = document !== null && (dirty(document) || document.saving)
  const { status, batch } = workbench
  const conflicted = status?.conflicts.some(entry => entry.path === path) ?? false
  const [moved, setMoved] = useState(batch.sequence)
  if (moved !== batch.sequence && (batch.all || batch.git || batch.paths.has(path))) setMoved(batch.sequence)
  const [acted, setActed] = useState(0)
  const eligible = !!status && !status.truncated && !conflicted && !status.untracked.some(entry => entry.path === path) && document?.snapshot?.kind === "text"
  const entry = [...status?.unstaged ?? [], ...status?.staged ?? []].find(entry => entry.path === path)
  const query = { path, target: "working" as const }
  const diff = useFileDiff(client, eligible ? query : null, `${moved}:${entry?.status}:${acted}`)
  const emptyIndex = eligible && diff.kind === "ready" && !diff.value.binary && diff.value.old === "" && !entry
  const visibilityKey = `${path}:${moved}`
  const [visibleEmpty, setVisibleEmpty] = useState<string | null>(null)
  useEffect(() => {
    if (!emptyIndex) return
    let disposed = false
    const parent = path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : ""
    void client.tree(parent).then(tree => {
      if (!disposed) setVisibleEmpty(tree.entries.some(entry => entry.path === path && !entry.ignored) ? visibilityKey : null)
    }, () => { if (!disposed) setVisibleEmpty(null) })
    return () => { disposed = true }
  }, [client, path, emptyIndex, visibilityKey])
  const base = eligible && diff.kind === "ready" && !diff.value.binary && (!emptyIndex || visibleEmpty === visibilityKey) ? diff.value : null
  const live = useLiveStructure(client, query, base, base && document ? document.draft : null)
  const hunkActions = useHunkActions({
    client, path, target: "working", shown: base?.structure ? { structure: base.structure, next: base.new } : null, edited,
    refresh: async () => { setActed(count => count + 1); await Promise.all([workbench.settle(new Set([path])), workbench.read(path)]) },
    report, confirm,
  })
  const currentAction = useRef(hunkActions.onHunkKey)
  currentAction.current = hunkActions.onHunkKey
  const stage = useCallback((hunk: HunkRef) => currentAction.current?.("stage", hunk), [])
  const structure = base ? live.structure : null
  const old = base?.old
  const stageDisabled = edited ? UNSAVED_HUNK : base?.new !== document?.draft || structure?.new_hash !== base?.structure?.new_hash || structure?.old_hash !== base?.structure?.old_hash ? UPDATING_CHANGES : undefined
  return useMemo(() => structure && old !== undefined ? { structure, old, stage, stageDisabled } : undefined, [structure, old, stage, stageDisabled])
}
