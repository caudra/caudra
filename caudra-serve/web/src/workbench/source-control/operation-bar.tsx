import { Button } from "#web/components/ui/button"
import { Notice } from "#web/components/surfaces/notice"
import type { GitOperation } from "@/workbench/schema"
import type { ActionDialog } from "../dialogs"

const COMMIT_TO_FINISH = "Resolve its conflicts and commit, or abort it."
/** Each operation as a command names it, as a sentence does, and how to finish it. */
const OPERATIONS: Record<GitOperation, { title: string; noun: string; finish: string }> = {
  merge: { title: "Merge", noun: "merge", finish: COMMIT_TO_FINISH },
  cherry_pick: { title: "Cherry Pick", noun: "cherry-pick", finish: COMMIT_TO_FINISH },
  revert: { title: "Revert", noun: "revert", finish: COMMIT_TO_FINISH },
  rebase: { title: "Rebase", noun: "rebase", finish: "Continue it with git in a terminal, or abort it." },
}

export function abortLabel(operation: GitOperation): string {
  return `Abort ${OPERATIONS[operation].title}`
}

type OperationBarProps = {
  operation: GitOperation
  busy: boolean
  abort: () => Promise<unknown>
  confirm: (dialog: ActionDialog) => void
}

/** Says a merge, cherry-pick, revert or rebase stopped partway, and offers to abort it. */
export function OperationBar({ operation, busy, abort, confirm }: OperationBarProps) {
  const { noun, finish } = OPERATIONS[operation]
  const label = abortLabel(operation)
  const ask = () => confirm({
    title: `${label}?`,
    description: `Git returns the branch and files to where they were before the ${noun} started. Resolved conflicts and other changes the ${noun} made are lost.`,
    action: label,
    destructive: true,
    run: async () => { await abort() },
  })
  return <div className="px-2 pb-2">
    <Notice tone="warning" action={<Button variant="outline" size="xs" className="pointer-coarse:min-h-11" disabled={busy} onClick={ask}>{label}</Button>}>
      A {noun} is in progress. {finish}
    </Notice>
  </div>
}
