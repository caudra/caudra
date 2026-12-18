import { useEffect, useState } from "react"
import { SlidersHorizontalIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { NodeId } from "@/lib/node"
import type { FreshWorktree } from "@/sessions/start"
import { useApp } from "@/store"
import { qualifiedRef, shortRef } from "@/workbench/compare"

export function WorktreeSettings({ node, request, update, disabled }: {
  node: NodeId
  request: FreshWorktree
  update: (value: FreshWorktree) => void
  disabled: boolean
}) {
  const [open, setOpen] = useState(false)
  const [branches, setBranches] = useState<string[] | null>(null)
  const client = useApp(state => state.worktreeClient)
  const { source, expected_branch, branch, base } = request
  const from = base ? shortRef(base) : expected_branch ?? "detached HEAD"
  useEffect(() => {
    if (!open) return
    let disposed = false
    void client({ node, worktree: source }).refs().then(
      refs => {
        if (!disposed) setBranches([
          ...refs.branches.map(ref => qualifiedRef("branch", ref.name)),
          ...refs.remotes.map(ref => qualifiedRef("remote", ref.name)),
        ])
      },
      () => { if (!disposed) setBranches([]) },
    )
    return () => { disposed = true }
  }, [open, node, source, client])
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger asChild>
      <Button type="button" variant="ghost" size="sm" disabled={disabled} aria-label={`Worktree settings: ${branch || "automatic name"} from ${from}`}
        className="min-w-0 max-w-full shrink gap-2 text-muted-foreground pointer-coarse:min-h-11">
        <span className="truncate">{branch && `${branch} `}from {from}</span><SlidersHorizontalIcon aria-hidden />
      </Button>
    </DialogTrigger>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>New worktree</DialogTitle>
        <DialogDescription>Start on a separate branch. Uncommitted changes stay in this checkout.</DialogDescription>
      </DialogHeader>
      <DialogBody className="grid gap-4">
        <label className="grid gap-1.5">New branch
          <Input value={branch ?? ""} placeholder="Automatic" autoCapitalize="none" autoCorrect="off" spellCheck={false}
            onChange={event => update({ ...request, branch: event.target.value })} />
        </label>
        <label className="grid min-w-0 gap-1.5">Start from
          <select aria-label="Start from" className="h-10 min-w-0 rounded-lg border border-input bg-background px-2 text-base sm:text-sm" value={base ?? ""}
            onChange={event => update({ ...request, base: event.target.value })}>
            <option value="">{expected_branch ?? "Detached HEAD"} (current checkout)</option>
            {base && !branches?.includes(base) && <option value={base}>{shortRef(base)}</option>}
            {branches?.map(ref => <option key={ref} value={ref}>{shortRef(ref)}</option>)}
          </select>
        </label>
        {branches?.length === 0 && <p role="status" className="text-xs text-muted-foreground">No other branches available. You can still start from this checkout.</p>}
      </DialogBody>
      <DialogFooter><DialogClose asChild><Button type="button">Done</Button></DialogClose></DialogFooter>
    </DialogContent>
  </Dialog>
}
