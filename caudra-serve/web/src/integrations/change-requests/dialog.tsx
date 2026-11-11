import { useCallback } from "react"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { useWorkbenchClient, useWorktree } from "@/workbench/use-worktree"
import { IntegrationFailure } from "../parts"
import { useIntegrationRead } from "../use-read"
import { RepoPullRequests } from "./list"

export default function PullRequestsDialog({ close, onCloseAutoFocus }: { close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const worktree = useWorktree()
  const client = useWorkbenchClient(worktree?.id ?? "", worktree?.node, worktree?.instance)
  const load = useCallback(() => client.status(), [client])
  const { data, error } = useIntegrationRead(load, worktree !== null)
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="max-h-[90dvh] overflow-auto sm:max-w-xl" onCloseAutoFocus={onCloseAutoFocus}>
      <DialogHeader><DialogTitle>Pull requests</DialogTitle><DialogDescription>Pull requests for the selected repository.</DialogDescription></DialogHeader>
      {!worktree && <p>Select a project or open a session first.</p>}
      {error !== null && <IntegrationFailure error={error} />}
      {worktree && !data && !error && <p role="status">Loading repository…</p>}
      {data && !data.remote && <p>This machine did not report a repository remote.</p>}
      {data?.remote && <RepoPullRequests host={data.remote.host} repo={data.remote.path} branch={data.branch} initiallyExpanded onOpen={close} />}
    </DialogContent>
  </Dialog>
}
