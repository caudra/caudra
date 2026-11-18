import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "#web/components/ui/alert-dialog"
import type { ListedSession } from "@/sessions/api"
import { actionFailed, useSessionLabel } from "#web/sessions/session-row"
import { heldInTerminal } from "#web/status/session-status"
import { useApp } from "@/store"

export const DELETE = "Delete"
export const HELD_IN_TERMINAL = "Open in a terminal"
const CANCEL = "Cancel"

export function deleteItemLabel(count: number): string {
  return count > 1 ? `Delete ${count} sessions…` : "Delete…"
}

export function deleteEffect(count: number): string {
  return count === 1
    ? "This deletes the session and its history, and unlinks it from board cards. You can't undo this. If it is working, it stops first."
    : "This deletes the sessions and their history, and unlinks them from board cards. You can't undo this. Any that are working stop first."
}

/** Whether a terminal holds any of `rows`, which keeps this page from deleting them. */
export function useAnyHeldInTerminal(rows: ListedSession[]): boolean {
  return useApp((state) => rows.some((row) => heldInTerminal(state, row.id)))
}

function Title({ rows }: { rows: ListedSession[] }) {
  const label = useSessionLabel(rows[0]!)
  return <AlertDialogTitle>{rows.length === 1 ? `Delete “${label}”?` : `Delete ${rows.length} sessions?`}</AlertDialogTitle>
}

/** Asks before deleting `rows`, then deletes them one after another. */
export function DeleteSessionsDialog({ rows, close }: { rows: ListedSession[]; close: () => void }) {
  const deleteSessions = useApp((state) => state.deleteSessions)
  return (
    <AlertDialog open onOpenChange={(open) => !open && close()}>
      <AlertDialogContent data-testid="delete-sessions-dialog">
        <AlertDialogHeader>
          <Title rows={rows} />
          <AlertDialogDescription>{deleteEffect(rows.length)}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            onClick={() => void deleteSessions(rows).catch(actionFailed)}
            data-testid="confirm-delete-session"
          >
            {DELETE}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
