import type { ActionDialog } from "#web/workbench/dialogs"
import { Refused } from "@/lib/api"
import { mediaError } from "./client"
import type { SaveState } from "./sheet-saver"
import { AGENT_EDITING, CHANGED_ON_DISK, KEPT_CHANGED, KEPT_NOT_SAVED, NOT_SAVED, SAVE_AS_COPY, SAVED, SAVING, STOPPED, UNSAVED } from "./sheet-words"

const PRECONDITION_FAILED = 412

/** Edits the file lacks and why, with Save as copy, and `drop`, which lets them go once the person
 * confirms it. */
export function HeldEdits({ testId, reason, copy, drop, confirm }: { testId: string; reason: string; copy: () => void; drop: ActionDialog; confirm: (dialog: ActionDialog) => void }) {
  return (
    <div role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid={testId}>
      <p>{reason}</p>
      <div className="flex flex-wrap">
        <button className="media-action" onClick={copy}>
          {SAVE_AS_COPY}
        </button>
        <button className="media-action" onClick={() => confirm(drop)}>
          {drop.action}
        </button>
      </div>
    </div>
  )
}

/** Where a view's edits are, as its toolbar says it. */
export function savedText(save: SaveState): string {
  switch (save.status) {
    case "saved":
      return SAVED
    case "unsaved":
      return UNSAVED
    case "saving":
      return SAVING
    case "stopped":
      return STOPPED
    case "conflict":
      return NOT_SAVED
    case "failed":
      return `${NOT_SAVED}: ${mediaError(save.error)}`
  }
}

/** What the toolbar says while an agent writes the file: that it does, and that the view's edits
 * are not in the file when their save failed. */
export function agentEditingText(save: SaveState): string {
  return save.status === "conflict" || save.status === "failed" ? `${AGENT_EDITING}. ${savedText(save)}` : AGENT_EDITING
}

/** Whether a write failed because the file is no longer the version it replaces. */
export function changedOnDisk(error: unknown): boolean {
  return error instanceof Refused && error.status === PRECONDITION_FAILED
}

/** Why the file refused a view's edits. */
export function conflictText(error: unknown): string {
  return changedOnDisk(error) ? CHANGED_ON_DISK : mediaError(error)
}

/** Why the file lacks the edits a closed view of it kept. */
export function keptText(error: unknown): string {
  return changedOnDisk(error) ? KEPT_CHANGED : `${KEPT_NOT_SAVED}: ${mediaError(error)}`
}

/** Why a prompt waits in vain for the edits to the file `title`, as the chat says it. */
export function unsavedReason(title: string, error: unknown): string {
  return changedOnDisk(error) ? `${title} changed on disk since it was opened` : `${title}: ${mediaError(error)}`
}
