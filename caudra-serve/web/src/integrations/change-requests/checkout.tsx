import { GitBranchIcon, GitBranchPlusIcon } from "lucide-react"
import { useContext, useRef, useState } from "react"
import { useShallow } from "zustand/react/shallow"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { nodeOf } from "@/lib/node"
import { everyProject, refusalRow, StoreContext, useApp } from "@/store"
import { useWorkbenchClient, useWorktree } from "#web/workbench/use-worktree"
import { IntegrationFailure } from "../parts"
import type { Capabilities, RequestRef } from "@/integrations/schema"
import { checkoutPlan, checkoutRemote, checkoutTarget, sameWorktree } from "./checkout-model"
import { requestNames } from "./naming"

export function CheckoutRequest({ request, capabilities }: { request: RequestRef; capabilities?: Capabilities }) {
  const projects = useApp(useShallow(everyProject))
  const current = useWorktree()
  const target = checkoutTarget(projects, request, current)
  const inPlace = sameWorktree(target?.tree ?? null, current)
  const client = useWorkbenchClient(target?.tree.id ?? "", target?.tree.node, target?.tree.instance)
  const hub = useApp(state => state.integrationsClient)
  const store = useContext(StoreContext)!
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const pending = useRef(false)
  const { noun, sigil } = requestNames(capabilities)
  const checkout = async (newWorktree: boolean) => {
    if (!target || pending.current || (!newWorktree && !inPlace)) return
    pending.current = true
    setBusy(true)
    setError(null)
    try {
      const [source, refs] = await Promise.all([hub.checkoutSource(request), client.refs()])
      const remote = checkoutRemote(target.tree, request, refs.remote_names)
      if (!remote) throw new Error(`This project has no remote for ${request.repo}`)
      const plan = checkoutPlan(source, request.number, remote)
      await client.fetchRemote({ remote, refspec: plan.refspec })
      const state = store.getState()
      if (newWorktree) {
        const { project } = target
        if (!await state.createWorktree(project.id, plan.branch, nodeOf(project), project.instance, plan)) {
          throw new Error(store.getState().refusals[refusalRow(project.id, nodeOf(project), project.instance)])
        }
      } else {
        await client.switchBranch(plan.upstream ?? plan.branch, `${noun} ${sigil}${request.number}`)
        await state.refreshProjects()
      }
    } catch (error) { setError(error) }
    finally { pending.current = false; setBusy(false) }
  }
  const reason = target ? undefined : `Open a project whose remote is ${request.host}/${request.repo} to check this out`
  return <>
    <DropdownMenu>
      <span title={reason}><DropdownMenuTrigger asChild><Button variant="outline" className="pointer-coarse:min-h-11" disabled={!target || busy}>{busy ? "Checking out…" : "Check out"}</Button></DropdownMenuTrigger></span>
      <DropdownMenuContent>
        <DropdownMenuItem className="items-start" onSelect={() => { void checkout(true) }}>
          <GitBranchPlusIcon className="mt-0.5" />
          <span className="flex flex-col gap-1">In a new worktree<span className="text-xs text-muted-foreground">Creates a separate folder and session. Leaves open worktrees unchanged.</span></span>
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!inPlace} className="items-start" onSelect={() => { void checkout(false) }}>
          <GitBranchIcon className="mt-0.5" />
          <span className="flex flex-col gap-1">In this worktree<span className="text-xs text-muted-foreground">Switches the branch you are working in.</span></span>
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
    {error !== null && <div className="basis-full"><IntegrationFailure error={error} /></div>}
  </>
}
