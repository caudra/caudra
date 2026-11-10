import { useState } from "react"

import type { HostedWorkbench } from "../editors"
import { ChangesSection } from "./changes"
import { useGitRunner, useRefs } from "./use-git"

/** The worktree's source control: its branch, changes and commit box. */
export function SourceControl({ hosted }: { hosted: HostedWorkbench }) {
  const { workbench, client } = hosted
  const git = useGitRunner(workbench.settle)
  const refs = useRefs(client, workbench.batch, git.generation)
  const [open, setOpen] = useState(true)
  return <div className="flex min-h-0 flex-1 flex-col">
    <ChangesSection hosted={hosted} git={git} refs={refs} open={open} toggle={() => setOpen(!open)} className={open ? "flex-1" : undefined} />
  </div>
}
