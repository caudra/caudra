import { useState } from "react"

import { HUNK_KEYS, hunkLines, keyText } from "#web/diff/hunk"
import { lineCount, type DiffStructure, type HunkRef } from "#web/diff/model"
import type { DiffViewProps } from "#web/diff/view"
import { undoToast } from "#web/lib/toast"
import type { workbenchClient } from "@/workbench/client"
import type { ActionDialog } from "./dialogs"
import { errorMessage } from "@/lib/error-message"
import type { HunkAction, HunkRequest } from "@/workbench/schema"

export const UNSAVED_HUNK = "Save or undo your edits to this file before you stage, unstage, or revert a hunk of it."
const LABELS: Record<HunkAction, string> = { stage: "Stage", unstage: "Unstage", revert: "Revert" }
const TARGET_ACTIONS: Record<HunkRequest["target"], HunkAction[]> = { working: ["stage", "revert"], staged: ["unstage"] }

/** The diff a hunk is read from: its structure, and the new text that structure describes. */
export type ShownDiff = { structure: DiffStructure; next: string }

type Options = {
  client: ReturnType<typeof workbenchClient>
  path: string
  from?: string
  target: HunkRequest["target"]
  /** Null where the diff takes no hunk actions. */
  shown: ShownDiff | null
  /** The file has edits that are not saved, which an action would race. */
  edited: boolean
  /** Reads the diff, the status and the file again. */
  refresh: () => Promise<void>
  report: (error: string | null) => void
  confirm: (dialog: ActionDialog) => void
}

/** Stage and Revert for each hunk of a working tree diff, Unstage for each of a staged one, as
 * header buttons and keys. A revert offers Undo, which writes back the text it replaced, unless
 * it empties the file, which may delete it: that asks first. */
export function useHunkActions({ client, path, from, target, shown, edited, refresh, report, confirm }: Options): Pick<DiffViewProps, "hunkActions" | "onHunkKey"> {
  const [busy, setBusy] = useState(false)
  if (!shown) return {}
  const run = async (action: HunkAction, hunk: HunkRef, diff: ShownDiff) => {
    setBusy(true)
    report(null)
    try {
      const { structure } = diff
      await client.hunk({ path, from: from ?? null, target, action, ...hunkLines(structure, hunk.index), old_hash: structure.old_hash, new_hash: structure.new_hash })
      if (action === "revert") {
        const { hash } = await client.read(path)
        undoToast(`Reverted a hunk of ${path}`, async () => { await client.write(path, diff.next, hash); await refresh() })
      }
    } catch (error) { report(errorMessage(error)) }
    finally { await refresh(); setBusy(false) }
  }
  const act = (action: HunkAction, hunk: HunkRef) => {
    if (busy || !TARGET_ACTIONS[target].includes(action)) return
    if (edited) { report(UNSAVED_HUNK); return }
    const { before, after } = hunkLines(shown.structure, hunk.index)
    if (action !== "revert" || before[1] > 0 || after[1] < lineCount(shown.next)) { void run(action, hunk, shown); return }
    confirm({
      title: "Revert hunk",
      description: `This hunk is every line of ${path}. Reverting it empties the file, or deletes it if the index has no copy of it. This cannot be undone.`,
      action: "Revert",
      destructive: true,
      run: () => run(action, hunk, shown),
    })
  }
  return {
    onHunkKey: act,
    hunkActions: hunk => TARGET_ACTIONS[target].map(action => <button key={action} type="button" aria-label={`${LABELS[action]} hunk`} disabled={busy} aria-disabled={edited}
      title={edited ? UNSAVED_HUNK : `${LABELS[action]} hunk (${keyText(HUNK_KEYS[action])})`} onClick={() => act(action, hunk)}>{LABELS[action]}</button>),
  }
}
