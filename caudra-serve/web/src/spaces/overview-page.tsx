import { useState, type CSSProperties } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"
import { FolderInputIcon, GaugeIcon, LayersIcon, PauseIcon, PencilIcon, PlayIcon, PlusIcon, Trash2Icon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { pressedOutsideControls, RowMenu } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { DeleteSpaceDialog } from "#web/spaces/delete-space-dialog"
import { AddItemsDialog } from "#web/spaces/item-dialogs"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { LoadFailed } from "#web/spaces/parts"
import { useSaveNow } from "#web/spaces/saved"
import { MoveDialog, PauseDialog, RenameDialog } from "#web/spaces/space-menu"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { CountPills, PausedPill, SpentBar, useSpaceCounts } from "#web/spaces/space-tree"
import { useOpenSpace } from "#web/spaces/switch"
import { ALL_SPACES, type SpaceId, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, byName, divided, isFixed, pausedBy, spentShare, type SpaceCounts } from "@/spaces/model"
import {
  ADD_ITEMS,
  DELETE,
  KEEP_WORK_APART,
  LIMIT_EVERYTHING,
  moreFor,
  MOVE_SPACE,
  NEW_SPACE,
  NEW_SPACE_INSIDE,
  PAUSE,
  pausedByText,
  READING_SPACES,
  RENAME,
  RESUME,
  resumedSpace,
  resumeNamed,
  SPACES,
  SPACES_DETAIL,
  SPACES_FAILED,
  spaceSummary,
  spendText,
  WHAT_SPACES_DO,
} from "@/spaces/text"
import { useApp } from "@/store"

const LIMITS = "Limits"
const LIMITS_FOR_ALL = "What you limit here holds in every space"
/** How far each space stands in from the one around it, in rem. */
const INDENT = 1.25
const LIMITS_PAGE = pageNamed("limits")

interface Asks {
  create: (parent: SpaceId) => void
  /** Asks where everything in the space goes, in a dialog that outlives its row. */
  remove: (space: SpaceView) => void
}

function SpaceRowMenu({ view, space, items, create, remove }: Asks & { view: SpacesView; space: SpaceView; items: SpaceItem[] }) {
  const { saveNow } = useSaveNow()
  const [open, setOpen] = useState<"pause" | "rename" | "move" | "add" | null>(null)
  const paused = pausedBy(view, space.id)
  const resume = ({ id, name }: SpaceView) => void saveNow({ kind: "change", id, patch: { paused: false } }, resumedSpace(name, ancestors(view, id).findLast((outer) => outer.paused)?.name))
  const dialog = { view, space, close: () => setOpen(null) }
  const asks = (question: NonNullable<typeof open>) => ({ movesFocus: true, onSelect: () => setOpen(question) })
  return (
    <>
      <RowMenu
        label={moreFor(space.name)}
        testId="space-more"
        actions={[
          { label: NEW_SPACE_INSIDE, icon: PlusIcon, movesFocus: true, onSelect: () => create(space.id) },
          { label: `${ADD_ITEMS}…`, icon: PlusIcon, ...asks("add") },
          paused === null ? { label: `${PAUSE}…`, icon: PauseIcon, ...asks("pause") } : { label: paused.id === space.id ? RESUME : resumeNamed(paused.name), icon: PlayIcon, onSelect: () => resume(paused) },
          ...(isFixed(space.id) ? [] : [
            { label: `${RENAME}…`, icon: PencilIcon, ...asks("rename") },
            { label: MOVE_SPACE, icon: FolderInputIcon, ...asks("move") },
            { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: () => remove(space) },
          ]),
        ]}
      />
      {open === "pause" && <PauseDialog {...dialog} />}
      {open === "rename" && <RenameDialog {...dialog} />}
      {open === "move" && <MoveDialog {...dialog} />}
      {open === "add" && <AddItemsDialog {...dialog} items={byName(items.filter(({ home }) => home !== space.id))} />}
    </>
  )
}

interface TreeProps extends Asks {
  view: SpacesView
  counts: Record<SpaceId, SpaceCounts>
  items: SpaceItem[]
  /** The space that was made last on this page. */
  made: SpaceId | null
}

function Row({ space, view, counts, items, made, ...asks }: TreeProps & { space: SpaceView }) {
  const openSpace = useOpenSpace()
  const paused = pausedBy(view, space.id)
  const share = spentShare(space)
  const baseline = space.parent === null
  const summary = spaceSummary(space, byName(items.filter(({ kind, home }) => kind === "project" && home === space.id)).map(({ name }) => name))
  return (
    <div
      className={cn("grid cursor-pointer grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 rounded-lg px-3 py-2 hover:bg-muted/60 md:grid-cols-[minmax(0,4fr)_minmax(0,5fr)_11rem_5.5rem]", space.id === made && "bg-accent")}
      onClick={(event) => { if (pressedOutsideControls(event)) openSpace(space.id) }}
      data-testid="space-row"
      data-space={space.id}
    >
      <div className="flex min-h-8 min-w-0 flex-wrap items-center gap-x-2 gap-y-1" style={{ paddingInlineStart: `${space.depth * INDENT}rem` }}>
        <Link to={pageAddress(LIMITS_PAGE, space.id)} className="min-w-0 font-medium wrap-anywhere underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring">{space.name}</Link>
        {paused !== null && <PausedPill label={paused.id === space.id ? undefined : pausedByText(paused.name)} />}
        <CountPills counts={counts[space.id]} />
      </div>
      <p className="min-w-0 text-xs wrap-anywhere text-muted-foreground max-md:order-1 max-md:empty:hidden max-md:col-span-2 max-md:pl-(--stand-in)" style={{ "--stand-in": `${space.depth * INDENT}rem` } as CSSProperties} data-testid="space-summary">
        {baseline ? <span className="block first-letter:uppercase">{summary ? `${summary} in every space` : LIMITS_FOR_ALL}</span> : summary}
      </p>
      <div className="flex min-w-0 flex-col gap-1 text-xs text-muted-foreground tabular-nums max-md:order-2 max-md:col-span-2 max-md:pl-(--stand-in) md:items-end" style={{ "--stand-in": `${space.depth * INDENT}rem` } as CSSProperties}>
        <span>{spendText(space)}</span>
        {share !== null && <SpentBar share={share} />}
      </div>
      <div className="flex justify-end">
        {baseline
          ? <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => openSpace(space.id)} data-testid="baseline-limits"><GaugeIcon aria-hidden />{LIMITS}</Button>
          : <SpaceRowMenu view={view} space={space} items={items} {...asks} />}
      </div>
    </div>
  )
}

/** The spaces in `parent`, each with a list of those in it, so a screen reader tells their depth too. */
function Branch({ parent, ...tree }: TreeProps & { parent: SpaceId | null }) {
  const spaces = tree.view.spaces.filter((space) => space.parent === parent)
  return spaces.length > 0 && (
    <ul className="flex flex-col">
      {spaces.map((space) => (
        <li key={space.id} className={cn("flex flex-col", space.parent === null && "[&>div]:rounded-b-none [&>div]:border-b [&>ul]:pt-1")}>
          <Row space={space} {...tree} />
          <Branch parent={space.id} {...tree} />
        </li>
      ))}
    </ul>
  )
}

/** What a space is for, while there is none. */
function NoSpaces({ create }: { create: () => void }) {
  const open = useOpenSpace()
  return (
    <EmptyState
      icon={LayersIcon}
      className="gap-3 py-16"
      data-testid="spaces-empty"
      action={
        <div className="flex flex-wrap justify-center gap-2">
          <Button className="pointer-coarse:min-h-11" onClick={create} data-testid="space-new-start"><PlusIcon aria-hidden />{NEW_SPACE}</Button>
          <Button variant="outline" className="pointer-coarse:min-h-11" onClick={() => open(ALL_SPACES)}>{LIMIT_EVERYTHING}</Button>
        </div>
      }
    >
      <span role="heading" aria-level={2} className="mb-1 block text-base font-medium text-foreground">{KEEP_WORK_APART}</span>
      <span className="block max-w-prose">{WHAT_SPACES_DO}</span>
    </EmptyState>
  )
}

/** Every space under the one around it: what is in it, what runs and waits, and what it spent. The first row holds what
 * goes for all of them. */
export function SpacesOverviewPage() {
  const view = useApp((state) => state.spaces)
  const failed = useApp((state) => state.spacesError !== null)
  const refreshSpaces = useApp((state) => state.refreshSpaces)
  const [parent, setParent] = useState<SpaceId | null>(null)
  const [made, setMade] = useState<SpaceId | null>(null)
  const [deleting, setDeleting] = useState<SpaceView | null>(null)
  const several = view !== null && divided(view)
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="spaces">
      <PageHeader
        title={SPACES}
        topic="spaces"
        description={SPACES_DETAIL}
        actions={several && <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setParent(ALL_SPACES)} data-testid="space-new-start"><PlusIcon aria-hidden />{NEW_SPACE}</Button>}
      />
      {failed && <LoadFailed retry={() => void refreshSpaces()}>{SPACES_FAILED}</LoadFailed>}
      {view === null ? !failed && <p role="status" className="text-muted-foreground">{READING_SPACES}</p>
        : several ? <Tree view={view} made={made} create={setParent} remove={setDeleting} />
        : <NoSpaces create={() => setParent(ALL_SPACES)} />}
      {view && parent !== null && <NewSpaceDialog view={view} parent={parent} close={() => setParent(null)} go={({ space }) => setMade(space ?? null)} />}
      {view && deleting && <DeleteSpaceDialog view={view} space={deleting} close={() => setDeleting(null)} go={() => setDeleting(null)} />}
    </div>
  )
}

function Tree(tree: Omit<TreeProps, "counts" | "items">) {
  const items = useApp((state) => state.spaceItems?.items) ?? []
  const counts = useSpaceCounts(tree.view)
  return <nav aria-label={SPACES} className="rounded-xl border p-1" data-testid="space-tree"><Branch parent={null} items={items} counts={counts} {...tree} /></nav>
}
