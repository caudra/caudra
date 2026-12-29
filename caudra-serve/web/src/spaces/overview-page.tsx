import { useEffect, useRef, useState, type CSSProperties } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"
import { FolderInputIcon, GaugeIcon, PauseIcon, PencilIcon, PlayIcon, PlusIcon, Trash2Icon } from "lucide-react"

import { pressedOutsideControls, RowMenu } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { fleetSearch } from "#web/lib/layout"
import { AddItems } from "#web/spaces/add-items"
import { DeleteSpaceDialog } from "#web/spaces/delete-space-dialog"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { LoadFailed } from "#web/spaces/parts"
import { useSaveNow } from "#web/spaces/saved"
import { MoveDialog, PauseDialog, RenameDialog } from "#web/spaces/space-menu"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { MachineNotes, ManagedNotice } from "#web/spaces/space-shown"
import { CountPills, PausedPill, SpentBar, useSpaceCounts } from "#web/spaces/space-tree"
import { useOpenSpace } from "#web/spaces/switch"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { ALL_SPACES, GENERAL, type SpaceId, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, byName, divided, isFixed, pausedBy, spaceOf, spentShare, type SpaceCounts } from "@/spaces/model"
import {
  ADD_ITEMS,
  DELETE,
  everythingIn,
  inEverySpace,
  moreFor,
  MOVE_SPACE,
  NEW_SPACE,
  NEW_SPACE_INSIDE,
  onlyIn,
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
/** How far each space stands in from the one around it, in rem. */
const INDENT = 1.25
const LIMITS_PAGE = pageNamed("limits")

/** What can be done with a space. On a machine that a hub manages only the things that stay on it can be added to one.
 * General has everything while it is the only space, so nothing can be added to it. It offers no space inside it, as a
 * new one belongs next to it. */
function SpaceRowMenu({ view, space, create }: { view: SpacesView; space: SpaceView; create: (parent: SpaceId) => void }) {
  const { saveNow } = useSaveNow()
  const [open, setOpen] = useState<"pause" | "rename" | "move" | "add" | "delete" | null>(null)
  const paused = pausedBy(view, space.id)
  const resume = ({ id, name }: SpaceView) => void saveNow({ kind: "change", id, patch: { paused: false } }, resumedSpace(name, ancestors(view, id).findLast((outer) => outer.paused)?.name))
  const close = () => setOpen(null)
  const dialog = { view, space, close }
  const asks = (question: NonNullable<typeof open>) => ({ movesFocus: true, onSelect: () => setOpen(question) })
  const add = divided(view) ? [{ label: `${ADD_ITEMS}…`, icon: PlusIcon, ...asks("add") }] : []
  return (
    <>
      <RowMenu
        label={moreFor(space.name)}
        testId="space-more"
        actions={view.managed_by !== null ? add : [
          ...(space.id === GENERAL ? [] : [{ label: NEW_SPACE_INSIDE, icon: PlusIcon, movesFocus: true, onSelect: () => create(space.id) }]),
          ...add,
          paused === null ? { label: `${PAUSE}…`, icon: PauseIcon, ...asks("pause") } : { label: paused.id === space.id ? RESUME : resumeNamed(paused.name), icon: PlayIcon, onSelect: () => resume(paused) },
          ...(isFixed(space.id) ? [] : [
            { label: `${RENAME}…`, icon: PencilIcon, ...asks("rename") },
            { label: MOVE_SPACE, icon: FolderInputIcon, ...asks("move") },
            { label: DELETE, icon: Trash2Icon, destructive: true, ...asks("delete") },
          ]),
        ]}
      />
      {open === "pause" && <PauseDialog {...dialog} />}
      {open === "rename" && <RenameDialog {...dialog} />}
      {open === "move" && <MoveDialog {...dialog} />}
      {open === "add" && <AddItems {...dialog} />}
      {open === "delete" && <DeleteSpaceDialog {...dialog} deleted={close} />}
    </>
  )
}

interface TreeProps {
  create: (parent: SpaceId) => void
  view: SpacesView
  counts: Record<SpaceId, SpaceCounts>
  items: SpaceItem[]
  /** The space that was made last on this page. */
  made: SpaceId | null
}

/** A space, and the way to its limits. While General is the only space, those are the limits of all spaces. */
function Row({ space, view, counts, items, made, create }: TreeProps & { space: SpaceView }) {
  const openSpace = useOpenSpace()
  const alone = !divided(view)
  const changeable = view.managed_by === null
  const limited = alone ? (spaceOf(view, ALL_SPACES) ?? space) : space
  const paused = pausedBy(view, space.id)
  const share = spentShare(limited)
  const baseline = limited.parent === null
  const summary = spaceSummary(limited, byName(items.filter(({ kind, home }) => kind === "project" && home === limited.id)).map(({ name }) => name))
  const own = alone ? onlyIn(space) : null
  const indent = `${limited.depth * INDENT}rem`
  const standIn = { "--stand-in": indent } as CSSProperties
  return (
    <div
      className={cn("grid cursor-pointer grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 rounded-lg px-3 py-2 hover:bg-muted/60 md:grid-cols-[minmax(0,4fr)_minmax(0,5fr)_11rem_minmax(5.5rem,auto)]", space.id === made && "bg-accent")}
      onClick={(event) => { if (pressedOutsideControls(event)) openSpace(limited.id) }}
      data-testid="space-row"
      data-space={space.id}
    >
      <div className="flex min-h-8 min-w-0 flex-wrap items-center gap-x-2 gap-y-1" style={{ paddingInlineStart: indent }}>
        <Link to={pageAddress(LIMITS_PAGE, limited.id)} search={fleetSearch} className="min-w-0 font-medium wrap-anywhere underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring">{space.name}</Link>
        {paused !== null && <PausedPill label={paused.id === space.id ? undefined : pausedByText(paused.name)} />}
        <CountPills counts={counts[space.id]} />
      </div>
      <p className="min-w-0 space-y-1 text-xs wrap-anywhere text-muted-foreground max-md:order-1 max-md:empty:hidden max-md:col-span-2 max-md:pl-(--stand-in)" style={standIn} data-testid="space-summary">
        {alone && changeable && <span className="block">{everythingIn(space.name)}</span>}
        {baseline ? (summary || changeable) && <span className="block first-letter:uppercase">{inEverySpace(summary, alone)}</span> : summary}
        {own !== null && <Link to={pageAddress(LIMITS_PAGE, space.id)} search={fleetSearch} className="inline-flex items-center underline underline-offset-2 hover:no-underline focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="space-own-limits">{own}</Link>}
      </p>
      <div className="flex min-w-0 flex-col gap-1 text-xs text-muted-foreground tabular-nums max-md:order-2 max-md:col-span-2 max-md:pl-(--stand-in) md:items-end" style={standIn}>
        <span>{spendText(limited)}</span>
        {share !== null && <SpentBar share={share} />}
      </div>
      <div className="flex items-center justify-end gap-1">
        {baseline && <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => openSpace(limited.id)} data-testid="baseline-limits"><GaugeIcon aria-hidden />{LIMITS}</Button>}
        {(alone ? changeable : !baseline) && <SpaceRowMenu view={view} space={space} create={create} />}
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

/** Every space under the one around it: what is in it, what runs and waits, and what it spent. The first row holds what
 * goes for all of them. While General is the only space, its row is the only one. */
export function SpacesOverviewPage() {
  const view = useApp((state) => state.spaces)
  const failed = useApp((state) => state.spacesError !== null)
  const refreshSpaces = useApp((state) => state.refreshSpaces)
  const [parent, setParent] = useState<SpaceId | null>(null)
  const [made, setMade] = useState<SpaceId | null>(null)
  const changeable = view !== null && view.managed_by === null
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="spaces">
      <PageHeader
        title={SPACES}
        topic="spaces"
        description={view && (divided(view) ? SPACES_DETAIL : WHAT_SPACES_DO)}
        actions={changeable && <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setParent(ALL_SPACES)} data-testid="space-new-start"><PlusIcon aria-hidden />{NEW_SPACE}</Button>}
      />
      {failed && <LoadFailed retry={() => void refreshSpaces()} data-testid="spaces-failed">{SPACES_FAILED}</LoadFailed>}
      {view === null && !failed && <p role="status" className="text-muted-foreground">{READING_SPACES}</p>}
      {view && (
        <>
          <ManagedNotice />
          <MachineNotes view={view} id={divided(view) ? ALL_SPACES : GENERAL} />
          <Tree view={view} made={made} create={setParent} />
          {parent !== null && <NewSpaceDialog view={view} parent={parent} close={() => setParent(null)} made={setMade} />}
        </>
      )}
    </div>
  )
}

function Tree({ made, ...tree }: Omit<TreeProps, "counts" | "items">) {
  const items = useApp((state) => state.spaceItems?.items) ?? []
  const counts = useSpaceCounts(tree.view)
  const list = useRef<HTMLElement>(null)
  const keepFocus = useKeptFocus()
  useEffect(() => {
    if (made !== null) list.current?.querySelector(`[data-space="${CSS.escape(made)}"]`)?.scrollIntoView({ block: "nearest" })
  }, [made])
  return <nav ref={list} aria-label={SPACES} className="rounded-xl border p-1" onFocus={keepFocus} data-testid="space-tree"><Branch parent={divided(tree.view) ? null : ALL_SPACES} items={items} counts={counts} made={made} {...tree} /></nav>
}
