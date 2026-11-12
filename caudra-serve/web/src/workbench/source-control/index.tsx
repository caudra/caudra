import type { HostedWorkbench } from "../editors"
import { SectionStack } from "../section-stack"
import { ChangesSection } from "./changes"
import { GraphSection } from "./graph"
import { useGitRunner, useRefs } from "./use-git"

/** The storage id of the split between Changes and the Graph, which every worktree shares. */
export const SPLIT_LAYOUT = "caudra-scm-split"

/** The worktree's source control: its changes above its commit graph, each
 * collapsible to its header, with a handle to resize them that the page remembers.
 * The graph reveals the shown commit tab's commit once the panel is `shown`. */
export function SourceControl({ hosted, shown }: { hosted: HostedWorkbench; shown: boolean }) {
  const git = useGitRunner(hosted)
  const refs = useRefs(hosted.client, hosted.workbench.batch, git.generation)
  return <SectionStack id={SPLIT_LAYOUT} sections={[
    { id: "changes", title: "Changes", defaultSize: "60%", render: (open, toggle) => <ChangesSection hosted={hosted} git={git} refs={refs} open={open} toggle={toggle} className="flex-1" /> },
    { id: "graph", title: "Graph", defaultSize: "40%", render: (open, toggle) => <GraphSection hosted={hosted} git={git} refs={refs} shown={shown} open={open} toggle={toggle} className="flex-1" /> },
  ]} />
}
