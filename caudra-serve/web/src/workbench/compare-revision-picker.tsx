import { toast } from "sonner"

import { worktreeKey } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"
import { compareItemLabel, shortRef, type CompareItem } from "@/workbench/compare"
import { useOpenComparison } from "./compare-selection"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { RevisionPicker } from "./source-control/branch-picker"
import { useRefs } from "./source-control/use-git"

export const COMPARE_WITH_REVISION = "Compare with revision"

/** Compare with Revision's picker, for the item that asks for a revision to compare with. */
export default function CompareRevisionPicker({ target }: { target: CompareItem }) {
  const close = useApp(state => state.setComparingRevision)
  const hosted = useHostedWorkbench(worktreeKey(target.worktree))
  if (hosted === undefined) return null
  return <RevisionDialog target={target} hosted={hosted} close={() => close(null)} />
}

/** Picks a revision and compares `target` there with `target` as it is. A file's revision is resolved to its commit first. */
function RevisionDialog({ target, hosted: { client, workbench }, close }: { target: CompareItem; hosted: HostedWorkbench; close: () => void }) {
  const refs = useRefs(client, workbench.batch, 0)
  const openComparison = useOpenComparison()
  const choose = async (rev: string) => {
    const id = target.kind === "file" ? (await client.compare({ base: rev, head: rev, direct: true })).base?.id : rev
    if (id) openComparison({ ...target, rev: id, revLabel: shortRef(rev) }, target)
  }
  return <RevisionPicker title={COMPARE_WITH_REVISION} description={`Pick a revision to compare ${compareItemLabel(target)} with.`} refs={refs} working={false} close={close}
    choose={rev => { if (rev !== undefined) choose(rev).catch((error: unknown) => { toast.error(errorMessage(error)) }) }} />
}
