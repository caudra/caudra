import { useState } from "react"
import { MoreHorizontalIcon } from "lucide-react"
import { toast } from "sonner"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { useApp } from "@/store"
import type { Capabilities, ChangeRequestDetail, Check, RequestRef } from "@/integrations/schema"
import { IntegrationFailure } from "../parts"
import { ConfirmButton } from "./confirm-button"
import { useInlineConfirm } from "./use-inline-confirm"
import { useOpenChangeRequest } from "./open"
import type { WriteAction } from "./use-write"

export const BRANCH_DELETED = "Branch deleted"
export const BRANCH_UPDATED = "Branch updated with the base branch"
export const WORKFLOWS_APPROVED = "Workflows approved"
export const APPROVE_WORKFLOWS = "Approve"
export const deleteBranchWarning = (branch: string, repo: string) => `Delete branch ${branch}? This deletes ${branch} from ${repo}. Local branches and worktrees do not change.`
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

export function BranchActions({ request, detail, capabilities, write }: Props) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const [menu, setMenu] = useState(false)
  const [deleted, setDeleted] = useState<string | null>(null)
  const head = `${detail.head_ref}:${detail.head_sha}`
  const canDelete = capabilities.delete_branch && detail.viewer.can_delete_branch && detail.state !== "open" && deleted !== head
  const remove = async () => {
    if (canDelete && await write.run(() => client.deleteBranch(request, detail.head_sha))) { setDeleted(head); setMenu(false); toast.success(BRANCH_DELETED) }
  }
  const { armed, ...confirm } = useInlineConfirm(() => { void remove() })
  const noun = capabilities.change_request_noun ?? "change request"
  const canRevert = capabilities.revert && detail.viewer.can_merge && detail.state === "merged"
  const revert = () => {
    if (!canRevert) return
    void write.run(async () => {
      const created = await client.revert(request)
      toast.success(`Revert ${noun} opened`, { action: { label: `Open ${capabilities.change_request_short_noun ?? noun}`, onClick: () => open({ ...request, number: created.number }) } })
    })
  }
  return <div className="flex flex-wrap gap-2">
    {canRevert && <ConfirmButton key={head} label="Revert changes" confirmation="Confirm revert?" variant="outline" disabled={write.busy} action={revert} />}
    {canDelete && <DropdownMenu open={menu} onOpenChange={setMenu}><DropdownMenuTrigger asChild><Button variant="outline" size="icon" aria-label="Branch actions" className="pointer-coarse:min-h-11 pointer-coarse:min-w-11" disabled={write.busy}><MoreHorizontalIcon className="size-4" /></Button></DropdownMenuTrigger>
      <DropdownMenuContent className="max-w-80">
        <DropdownMenuItem asChild variant="destructive" onSelect={event => event.preventDefault()}>
          <button {...confirm} disabled={write.busy} className="w-full pointer-coarse:min-h-11">{armed ? "Confirm delete?" : <>Delete branch <span className="break-all font-mono">{detail.head_ref}</span></>}</button>
        </DropdownMenuItem>
        <p className="px-2 py-1 text-sm">{deleteBranchWarning(detail.head_ref, request.repo)}</p>
        {write.error != null && <IntegrationFailure error={write.error} />}
      </DropdownMenuContent>
    </DropdownMenu>}
  </div>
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
