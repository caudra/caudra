import type { CSSProperties } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"
import { PauseIcon } from "lucide-react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { Progress } from "#web/components/ui/progress"
import { nextSearch, SPACES_PAGE } from "#web/spaces/search"
import type { SpaceId, SpaceItem, SpacesView, SpaceView } from "@/spaces/api"
import { byName, countsBySpace, pausedBy, spentShare, type SpaceCounts } from "@/spaces/model"
import { PAUSED, runningText, SPACES, spaceSummary, spendText, waitingText } from "@/spaces/text"
import { useApp } from "@/store"

const WHOLE = 1
const PERCENT = 100
/** The share of a budget from which its bar warns that little is left. */
export const NEARLY_SPENT = 0.8
/** How far the name of the outermost row stands in, and each other row from the one around it, in rem. */
const EDGE = 0.625
const INDENT = 1.25
/** How far the line beside the rows in a space stands in from its name, in rem. */
const LINE = 0.25

/** What runs and what waits in each space, following the sessions as they change. */
export function useSpaceCounts(view: SpacesView): Record<SpaceId, SpaceCounts> {
  return JSON.parse(useApp((state) => JSON.stringify(countsBySpace(view, state)))) as Record<SpaceId, SpaceCounts>
}

export function CountPills({ counts: { running, waiting } }: { counts: SpaceCounts }) {
  return (
    <>
      {running > 0 && <StatusPill size="sm" tone="busy" live label={runningText(running)} data-testid="space-running" />}
      {waiting > 0 && <StatusPill size="sm" tone="warn" label={waitingText(waiting)} data-testid="space-waiting" />}
    </>
  )
}

/** Says that a space is paused, over several lines when the name of the space that pauses it is long. */
export const PausedPill = ({ label = PAUSED }: { label?: string }) => <StatusPill size="sm" icon={PauseIcon} label={label} className="h-auto shrink border-border whitespace-normal wrap-anywhere [&>svg]:shrink-0" data-testid="space-paused" />

/** How much of its budget a space spent, as a thin bar. The words beside it say the same. */
export function SpentBar({ share, className = "w-24" }: { share: number; className?: string }) {
  return (
    <Progress
      aria-hidden
      value={Math.min(share, WHOLE) * PERCENT}
      className={cn("bg-foreground/10", className)}
      indicatorClassName={share >= WHOLE ? "bg-destructive" : share >= NEARLY_SPENT ? "bg-amber-500" : undefined}
    />
  )
}

interface TreeProps {
  view: SpacesView
  counts: Record<SpaceId, SpaceCounts>
  /** Every item of this machine, once they are read. */
  items: SpaceItem[]
  selected: SpaceId
}

function Row({ space, view, counts, items, selected }: TreeProps & { space: SpaceView }) {
  const projects = byName(items.filter(({ kind, home }) => kind === "project" && home === space.id)).map(({ name }) => name)
  const summary = spaceSummary(space, projects)
  const share = spentShare(space)
  return (
    <Link
      to={SPACES_PAGE}
      search={(previous) => nextSearch(previous, { space: space.id, edit: undefined, undo: undefined })}
      aria-current={space.id === selected ? "page" : undefined}
      className="grid min-h-11 grid-cols-[minmax(0,1fr)_fit-content(50%)] content-center items-baseline gap-x-3 gap-y-1 rounded-lg py-2 pr-2.5 text-sm hover:bg-muted/60 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring lg:aria-[current=page]:bg-accent"
      style={{ paddingInlineStart: `${EDGE + space.depth * INDENT}rem` }}
      data-testid="space-row"
      data-space={space.id}
    >
      <span className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <span className="min-w-0 font-medium wrap-anywhere">{space.name}</span>
        {pausedBy(view, space.id) !== null && <PausedPill />}
        <CountPills counts={counts[space.id]} />
      </span>
      <span className="text-right text-xs text-muted-foreground tabular-nums">{spendText(space)}</span>
      {(summary !== "" || share !== null) && <span className="min-w-0 text-xs wrap-anywhere text-muted-foreground" data-testid="space-summary">{summary}</span>}
      {share !== null && <SpentBar share={share} />}
    </Link>
  )
}

/** The spaces in `parent` as a list beside a line, each with the list of those in it, so a screen reader tells their
 * depth too. */
function Branch({ parent, ...tree }: TreeProps & { parent: SpaceView | null }) {
  const spaces = tree.view.spaces.filter((space) => space.parent === (parent?.id ?? null))
  if (spaces.length === 0) return null
  return (
    <ul
      className={cn("relative flex flex-col", parent === null ? "p-1" : "before:pointer-events-none before:absolute before:inset-y-0.5 before:start-(--line) before:border-l before:border-border")}
      style={parent === null ? undefined : { "--line": `${EDGE + parent.depth * INDENT + LINE}rem` } as CSSProperties}
    >
      {spaces.map((space) => (
        <li key={space.id}>
          <Row space={space} {...tree} />
          <Branch parent={space} {...tree} />
        </li>
      ))}
    </ul>
  )
}

/** Every space under the one around it: what runs and waits in it, whether it is paused, and what it spent. */
export function SpaceTree(tree: TreeProps) {
  return <nav aria-label={SPACES} data-testid="space-tree"><Branch parent={null} {...tree} /></nav>
}
