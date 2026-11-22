import { useState } from "react"
import { GitPullRequestClosedIcon, GitPullRequestDraftIcon, Trash2Icon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import type { Capabilities, ChangeRequestDetail, Check, RequestRef } from "@/integrations/schema"
import { ConfirmButton } from "./confirm-button"
import { useOpenChangeRequest } from "./open"
import type { WriteAction } from "./use-write"

export const BRANCH_DELETED = "Branch deleted"
export const BRANCH_UPDATED = "Branch updated with the base branch"
export const WORKFLOWS_APPROVED = "Workflows approved"
export const APPROVE_WORKFLOWS = "Approve"
export const REQUEST_ACTIONS = "More actions"
export const CONVERT_TO_DRAFT = "Convert to draft"
export const REVERT_CHANGES = "Revert changes"
export const REVERT = "Revert"
export const DELETE_BRANCH = "Delete branch"
export const deleteBranchTitle = (branch: string) => `Delete branch ${branch}?`
export const deleteBranchDetail = (branch: string, repo: string) => `This deletes ${branch} from ${repo}. Local branches and worktrees do not change.`
export const closeDetail = (noun: string) => `You can reopen the ${noun} later.`
export const revertDetail = (noun: string) => `This opens a new ${noun} that undoes these changes.`
type Props = { request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities; write: WriteAction }

export function BranchUpdate({ request, detail, capabilities, write }: Props) {
  const client = useApp(state => state.integrationsClient)
  if (detail.state !== "open" || !detail.behind_by) return null
  const updates = detail.viewer.can_update_branch && capabilities.update_methods.map(method => <Button key={method} variant="outline" size="xs" className="pointer-coarse:min-h-11" disabled={write.busy} onClick={() => {
    void write.run(() => client.updateBranch(request, { method, expected_head_sha: detail.head_sha })).then(saved => { if (saved) toast.success(BRANCH_UPDATED) })
  }}>{method === "merge" ? "Update branch" : "Update with rebase"}</Button>)
  return <Notice tone="warning" action={updates && updates.length > 0 && updates}>
    <p>This branch is out of date with {detail.base_ref} by {detail.behind_by} {detail.behind_by === 1 ? "commit" : "commits"}</p>
  </Notice>
}

/** The rarer and destructive actions on a request, in one menu: close, convert to draft, revert, and delete its branch. */
export function BranchActions({ request, detail, capabilities, write }: Props) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const [asking, setAsking] = useState<"close" | "revert" | "delete" | null>(null)
  const [deleted, setDeleted] = useState<string | null>(null)
  const head = `${detail.head_ref}:${detail.head_sha}`
  const noun = capabilities.change_request_noun ?? "change request"
  const canClose = detail.permissions.close && detail.state === "open"
  const canDraft = canClose && capabilities.drafts && !detail.draft
  const canDelete = capabilities.delete_branch && detail.viewer.can_delete_branch && detail.state !== "open" && deleted !== head
  const canRevert = capabilities.revert && detail.viewer.can_merge && detail.state === "merged"
  const close = () => { if (canClose) void write.run(() => client.state(request, "closed")) }
  const remove = async () => {
    if (canDelete && await write.run(() => client.deleteBranch(request, detail.head_sha))) { setDeleted(head); toast.success(BRANCH_DELETED) }
  }
  const revert = () => {
    if (!canRevert) return
    void write.run(async () => {
      const created = await client.revert(request)
      toast.success(`Revert ${noun} opened`, { action: { label: `Open ${capabilities.change_request_short_noun ?? noun}`, onClick: () => open({ ...request, number: created.number }) } })
    })
  }
  const actions: RowAction[] = [
    ...(canDraft ? [{ label: CONVERT_TO_DRAFT, icon: GitPullRequestDraftIcon, disabled: write.busy, onSelect: () => { void write.run(() => client.state(request, "draft")) }, testId: "convert-to-draft" }] : []),
    ...(canRevert ? [{ label: REVERT_CHANGES, icon: Undo2Icon, disabled: write.busy, movesFocus: true, onSelect: () => setAsking("revert"), testId: "revert-request" }] : []),
    ...(canClose ? [{ label: `Close ${noun}`, icon: GitPullRequestClosedIcon, destructive: true, disabled: write.busy, movesFocus: true, onSelect: () => setAsking("close"), testId: "close-request" }] : []),
    ...(canDelete ? [{ label: `Delete branch ${detail.head_ref}`, icon: Trash2Icon, destructive: true, disabled: write.busy, movesFocus: true, onSelect: () => setAsking("delete"), testId: "delete-branch" }] : []),
  ]
  if (!actions.length) return null
  const answer = (shown: boolean) => { if (!shown) setAsking(null) }
  return <>
    <RowMenu label={REQUEST_ACTIONS} actions={actions} testId="branch-actions" />
    <ConfirmAction open={asking === "close"} onOpenChange={answer} title={`Close ${noun}?`} detail={closeDetail(noun)} confirm={`Close ${noun}`} onConfirm={close} testId="confirm-close-request" />
    <ConfirmAction open={asking === "revert"} onOpenChange={answer} title={`${REVERT_CHANGES}?`} detail={revertDetail(noun)} confirm={REVERT} destructive={false} onConfirm={revert} testId="confirm-revert-request" />
    <ConfirmAction open={asking === "delete"} onOpenChange={answer} title={deleteBranchTitle(detail.head_ref)} detail={deleteBranchDetail(detail.head_ref, request.repo)} confirm={DELETE_BRANCH} onConfirm={() => { void remove() }} testId="confirm-delete-branch" />
  </>
}

export function WorkflowApproval({ request, detail, capabilities, write, checks }: Props & { checks: Check[] }) {
  const client = useApp(state => state.integrationsClient)
  const count = checks.filter(check => check.conclusion === "action_required").length
  if (!count) return null
  return <Notice tone="info" action={capabilities.approve_workflows && detail.viewer.can_approve_workflows && <ConfirmButton key={detail.head_sha} label={APPROVE_WORKFLOWS} confirmation="Confirm approve?" size="xs" disabled={write.busy} action={() => {
    void write.run(() => client.approveWorkflows(request, detail.head_sha)).then(saved => { if (saved) toast.success(WORKFLOWS_APPROVED) })
  }} />}>
    <p>{count} {count === 1 ? "workflow" : "workflows"} awaiting approval</p>
  </Notice>
}
