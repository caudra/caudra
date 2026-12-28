import { Fragment, useEffect, useState, type ComponentProps, type FocusEvent, type ReactNode } from "react"
import { Link, useRouterState } from "@tanstack/react-router"
import { FolderInputIcon, LayersIcon, Share2Icon, UnlinkIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { StatusPill } from "#web/components/surfaces/status-pill"
import type { RowAction } from "#web/components/surfaces/list-card"
import { PageHeader } from "#web/fleet/layout"
import type { MessagingView } from "#web/messaging/search"
import { MoveItemDialog, ShareItemDialog, StopSharingDialog } from "#web/spaces/item-dialogs"
import { LoadFailed, SpaceSelect } from "#web/spaces/parts"
import { openList, pageAddress, pageNamed, usePageSpace, usePickedSpace, useSpaceAddress, type SpacePageId } from "#web/spaces/space-pages"
import { pathText } from "#web/spaces/switch"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import type { Computer } from "@/computers/api"
import { inSpace } from "@/env/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import type { Project } from "@/projects/api"
import { ALL_SPACES, GENERAL, type ItemKind, type ItemRef, type SpaceId, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { divided, isMovable, itemKey, spaceOf, staysHere, within } from "@/spaces/model"
import { splitName } from "@/spaces/names"
import { pickedSpaces } from "@/spaces/scope"
import { alsoInside, CONTENTS_FAILED, countIn, fromSpace, inAndSharedWith, moreElsewhere, MOVE_ITEM, READING_CONTENTS, SHARE_ITEM, sharedWith, SPACE, SPACE_GONE, spaceLabel, STOP_SHARING, stopSharingWith } from "@/spaces/text"
import { followsSpaces, remoteMachines, useApp } from "@/store"

export const LINK = "text-foreground underline decoration-muted-foreground/50 underline-offset-2 hover:decoration-current focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:inline-flex pointer-coarse:min-h-11 pointer-coarse:items-center"

/** Reads what the spaces hold as the caller opens, and again for each `page` it shows. Nothing tells of a thing that is new
 * in General, so what was read before may lack it, and stays until the answer is here. */
export function useReadItems(page?: string) {
  const reread = useApp((state) => state.refreshSpaceItems)
  useEffect(() => void reread(), [page, reread])
}

/** The page `id`, once it is known what its space holds. A page of every space leaves nothing out, so it does not wait. */
export function ScopedPage({ id, children }: { id: SpacePageId; children: ReactNode }) {
  const space = usePageSpace()
  const several = useApp(({ spaces }) => spaces !== null && divided(spaces))
  const isRead = useApp((state) => state.spaceItems !== null)
  const failed = useApp((state) => state.spaceItemsError !== null)
  const reread = useApp((state) => state.refreshSpaceItems)
  const shown = space === null || isRead
  return (
    <>
      {several && failed && <LoadFailed retry={() => void reread()} data-testid="space-contents-failed">{CONTENTS_FAILED}</LoadFailed>}
      {shown ? children : <PageHeader title={pageNamed(id).label} />}
      {!shown && !failed && <p role="status" className="text-sm text-muted-foreground">{READING_CONTENTS}</p>}
    </>
  )
}

/** Looks up the first entry of a list with a key. Every row of a page looks one up, so each list is indexed once. */
function indexed<T>(keyOf: (entry: T) => string): (list: readonly T[]) => ReadonlyMap<string, T> {
  const indexes = new WeakMap<readonly T[], ReadonlyMap<string, T>>()
  return (list) => {
    const index = indexes.get(list) ?? new Map<string, T>(list.toReversed().map((entry) => [keyOf(entry), entry]))
    indexes.set(list, index)
    return index
  }
}
const itemsByKey = indexed<SpaceItem>(itemKey)
const computersById = indexed<Computer>(({ id }) => id)
/** By the ID the spaces know a project by, or by the one of its folder where the machine tells no other. */
const projectsById = indexed<Project>(({ project_id, id }) => project_id ?? id)

/** Whether a machine has the spaces of this server, as it last said. It keeps them while it is offline. */
export const hasTheseSpaces = ({ spaces }: LinkedNode) => spaces?.blocked === null && spaces.confirmed !== null

/** What the hub lists of a thing, and the spaces whose pages have it: its own first, then those it is shared with. The name
 * of a topic or secret tells its space, also where the hub lists none. A listed project tells its spaces itself, also before
 * the hub lists it. The hub knows a computer of a linked machine only once it was moved or shared, and then by its ID alone.
 * So the machine tells its name, and one that the hub does not know is in General if its machine has these spaces. While a
 * machine does not follow them, its computers are in none. */
function useItems(): Pick<Held, "itemOf" | "spacesOf"> {
  const items = useApp((state) => state.spaceItems && itemsByKey(state.spaceItems.items))
  const machines = useApp(useShallow(remoteMachines))
  const listings = useApp(useShallow((state) => machines.map(({ id }) => state.computers[id]?.listing)))
  const trees = useApp(useShallow((state) => [state.projectTree, ...machines.filter(hasTheseSpaces).map(({ id }) => state.nodeProjects[id])]))
  const linked = (kind: ItemKind, id: string) => {
    if (kind !== "computer") return null
    for (const [at, listing] of listings.entries()) {
      const computer = listing && computersById(listing).get(id)
      if (computer) return { name: computer.name, machine: machines[at]! }
    }
    return null
  }
  const itemOf = (kind: ItemKind, id: string): SpaceItem | undefined => {
    const item = items?.get(itemKey({ kind, item: id }))
    const project = kind === "project" ? trees.map((tree) => tree && projectsById(tree).get(id)).find(Boolean) : undefined
    const [home, ...others] = project?.spaces ?? []
    if (project && home) {
      const shared = others.map((space) => item?.shared.find((share) => share.space === space) ?? { space, access: "use" as const })
      return { kind, item: id, name: project.name, detail: project.root, ...item, home, shared }
    }
    if (!item && !isMovable(kind)) {
      const { space, name } = splitName(id)
      return { kind, item: id, name, detail: "", home: space, shared: [] }
    }
    const computer = linked(kind, id)
    if (computer === null) return item
    const { name, machine } = computer
    const placed = item ?? (items && hasTheseSpaces(machine) ? { kind, item: id, home: GENERAL, shared: [] } : undefined)
    return placed && !machine.spaces?.blocked ? { ...placed, name, detail: machine.label } : undefined
  }
  const spacesOf = (kind: ItemKind, id: string): SpaceId[] => {
    const item = itemOf(kind, id)
    if (item) return [item.home, ...item.shared.map(({ space }) => space)]
    return linked(kind, id) === null ? [GENERAL] : []
  }
  return { itemOf, spacesOf }
}

/** What a list holds: the things of one space with those others share with it, or the things of every space. */
export interface Held {
  /** Null while there is only General, as nothing names a space then. */
  view: SpacesView | null
  /** The space of the list, null for every space. */
  space: SpaceView | null
  itemOf: (kind: ItemKind, id: string) => SpaceItem | undefined
  /** The spaces whose pages have the thing `id`, its own first. None has a computer of a machine with spaces of its own. */
  spacesOf: (kind: ItemKind, id: string) => SpaceId[]
  /** Whether the list has the thing `id`. */
  shows: (kind: ItemKind, id: string) => boolean
  /** Whether the thing `id` lives in another space, which shares it with this one. */
  sharedIn: (kind: ItemKind, id: string) => boolean
  /** Those of `all` that the list has, the ones of the space itself first. */
  pick: <T>(kind: ItemKind, all: readonly T[], idOf: (thing: T) => string) => T[]
}

/** What the open page lists, or what the sidebar does, which goes by the picked space. */
export function useHeld(at: "page" | "sidebar" = "page"): Held {
  const view = useApp(({ spaces }) => (spaces !== null && divided(spaces) ? spaces : null))
  const shown = usePageSpace()
  const picked = useApp((state) => state.space)
  const space = at === "page" ? shown : ((view && picked !== null && spaceOf(view, picked)) || null)
  const { itemOf, spacesOf } = useItems()
  const shows = (kind: ItemKind, id: string) => space === null || spacesOf(kind, id).includes(space.id)
  const sharedIn = (kind: ItemKind, id: string) => itemOf(kind, id)?.shared.some((share) => share.space === space?.id) === true
  return {
    view, space, itemOf, spacesOf, shows, sharedIn,
    pick: (kind, all, idOf) => {
      const listed = all.filter((thing) => shows(kind, idOf(thing)))
      const from = (others: boolean) => listed.filter((thing) => sharedIn(kind, idOf(thing)) === others)
      return [...from(false), ...from(true)]
    },
  }
}

/** Tells whether a thing is in the picked space or one in it, or shared with one of them, as every thing is while none is
 * picked. The lists beside the pages go by it, as the projects and sessions do. */
export function useInPicked(kind: ItemKind): (id: string) => boolean {
  const space = usePickedSpace()
  const spaces = useApp((state) => state.spaces)
  const items = useApp((state) => state.spaceItems && itemsByKey(state.spaceItems.items))
  const picked = pickedSpaces({ space, spaces })
  return (id) => {
    const item = items?.get(itemKey({ kind, item: id }))
    return picked === null || [item?.home ?? GENERAL, ...(item?.shared ?? []).map((share) => share.space)].some((held) => picked.has(held))
  }
}

/** The space a new thing goes to. */
export interface NewHome {
  into: SpaceId
  /** Whether the picked space is deleted. Its field says so, and the form saves nothing until another one is picked. */
  gone: boolean
  /** What a request says of it: nothing where the server takes that space anyway, as older machines know no spaces. */
  space: SpaceId | undefined
  /** Picks another one. */
  move: (space: SpaceId) => void
  /** Asks for it on a page of every space. */
  field: ReactNode
  /** Names it after `words` on the page of one space. */
  title: (words: string) => string
}

/** Where a new thing goes to: the space that the page shows, or that the sidebar does for a form on no page (`at`). While
 * that is every space, its field picks one, which is General at first, or the space `original` of what the new thing copies.
 * A machine `node` that does not follow these spaces is asked for none. */
export function useNewHome({ hint, node = SELF_NODE, original = GENERAL, at }: { hint?: string; node?: NodeId; original?: SpaceId; at?: "page" | "sidebar" } = {}): NewHome {
  const { view, space } = useHeld(at)
  const follows = useApp((state) => followsSpaces(state, node))
  const [picked, setPicked] = useState<SpaceId | null>(null)
  const into = view && follows ? (picked ?? space?.id ?? original) : original
  const gone = view !== null && into === picked && spaceOf(view, picked) === undefined
  const home = view && space && spaceOf(view, into)
  return {
    into,
    gone,
    space: into === original ? undefined : into,
    move: setPicked,
    title: (words) => inSpace(words, view && home ? pathText(view, home) : null),
    field: view !== null && space === null && follows && (
      <SpaceSelect label={SPACE} hint={hint} value={gone ? undefined : into} onChange={setPicked} spaces={view.spaces.filter(({ id }) => id !== ALL_SPACES)} problem={gone ? SPACE_GONE : null} testId="new-thing-space" />
    ),
  }
}

/** Names spaces beside a thing. A long name breaks inside the pill. */
function PlacePill(props: ComponentProps<typeof StatusPill>) {
  return <StatusPill size="sm" className="h-auto max-w-full whitespace-normal wrap-anywhere [&>svg]:shrink-0" data-testid="item-place" {...props} />
}

/** Where a thing in a list is from: its space on a page of every space, and on a page of one the space that shares it or
 * the ones it is shared with. */
export function ItemPlace({ kind, id }: { kind: ItemKind; id: string }) {
  const { view, space, itemOf } = useHeld()
  const item = itemOf(kind, id)
  const home = view && item && spaceOf(view, item.home)
  if (!home) return null
  const label = (of: SpaceId) => spaceLabel(view, of) ?? ""
  const others = item.shared.map((share) => label(share.space))
  const share = item.shared.find((known) => known.space === space?.id)
  const title = pathText(view, home)
  if (share) return <PlacePill icon={Share2Icon} label={fromSpace(label(home.id), share.access)} title={title} />
  if (space === null) return <PlacePill icon={LayersIcon} label={inAndSharedWith(label(home.id), others)} title={title} />
  return others.length > 0 && <PlacePill icon={Share2Icon} label={sharedWith(others)} />
}

type Question = { ask: "move" | "share"; of: ItemRef } | { ask: "stop"; of: ItemRef; space: SpaceId }

export interface ItemMenu {
  actions: (kind: ItemKind, id: string) => RowAction[]
  dialogs: ReactNode
  /** For the element around the rows, which takes the focus when the row that had it leaves the list. */
  keepFocus: (event: FocusEvent<HTMLElement>) => void
}

/** What the menu of a row offers to do with the space of its thing, and the dialogs for it, which the page shows once. A
 * machine that a hub manages still decides over the things that stay on it. */
export function useItemMenu(at?: "page" | "sidebar"): ItemMenu {
  const { view, space, itemOf, sharedIn } = useHeld(at)
  const [asked, setAsked] = useState<Question | null>(null)
  const keepFocus = useKeptFocus(asked !== null)
  const about = asked === null ? undefined : itemOf(asked.of.kind, asked.of.item)
  const close = () => setAsked(null)
  const actions = (kind: ItemKind, id: string): RowAction[] => {
    const item = itemOf(kind, id)
    if (view === null || item === undefined || (view.managed_by !== null && !staysHere(kind))) return []
    const of = { kind, item: id }
    const stop = (from: SpaceId, label: string): RowAction => ({ label, icon: UnlinkIcon, movesFocus: true, onSelect: () => setAsked({ ask: "stop", of, space: from }), testId: "item-stop-sharing" })
    if (space !== null && sharedIn(kind, id)) return [stop(space.id, STOP_SHARING)]
    return [
      ...(isMovable(kind) ? [{ label: MOVE_ITEM, icon: FolderInputIcon, movesFocus: true, onSelect: () => setAsked({ ask: "move", of }), testId: "item-move" }] : []),
      { label: SHARE_ITEM, icon: Share2Icon, movesFocus: true, onSelect: () => setAsked({ ask: "share", of }), testId: "item-share" },
      ...item.shared.map((share) => stop(share.space, stopSharingWith(spaceLabel(view, share.space) ?? ""))),
    ]
  }
  const from = asked?.ask === "stop" && view !== null ? spaceOf(view, asked.space) : undefined
  return {
    actions,
    keepFocus,
    dialogs: view && about && (
      <>
        {asked?.ask === "move" && <MoveItemDialog view={view} item={about} close={close} />}
        {asked?.ask === "share" && <ShareItemDialog view={view} item={about} close={close} />}
        {from && <StopSharingDialog space={from} item={about} close={close} />}
      </>
    ),
  }
}

/** For each of the things `ids` that a page of every space lists, the spaces whose pages have it. Asks the hub again once
 * there is one that it should name and did not yet, such as a new one. */
export function useSpacesOf(kind: ItemKind, ids: readonly string[]): SpaceId[][] {
  const { view, itemOf, spacesOf } = useHeld()
  const isRead = useApp((state) => state.spaceItems !== null)
  const reread = useApp((state) => state.refreshSpaceItems)
  const unnamed = view !== null && isRead ? ids.filter((id) => itemOf(kind, id) === undefined && spacesOf(kind, id).length > 0).join() : ""
  useEffect(() => { if (unnamed !== "") void reread() }, [unnamed, reread])
  return ids.map((id) => spacesOf(kind, id))
}

/** What the page of a space leaves out of the rows of a page of every space: those that the pages of the spaces in it have,
 * and all others. Each row is given by the spaces whose pages have it, and each number is what the page behind it lists.
 * `view` is the one that lists the rows, on the page with several. */
export function PageFoot({ rows, view: listedIn }: { rows: readonly SpaceId[][]; view?: MessagingView }) {
  const { view, space } = useHeld()
  const address = useSpaceAddress()
  const page = address?.page
  const list = useRouterState({ select: ({ location }) => address && openList(address, { ...location.search, ...(listedIn && { view: listedIn }) }), structuralSharing: true })
  if (view === null || space === null || !page) return null
  const left = rows.filter((spaces) => !spaces.includes(space.id))
  if (left.length === 0) return null
  const counts = new Map<SpaceId, number>()
  for (const id of rows.flat()) counts.set(id, (counts.get(id) ?? 0) + 1)
  const inside = within(view, space.id)
  const leftOut = new Set(left.flat().filter((id) => inside.has(id)))
  const inner = view.spaces.filter(({ id }) => leftOut.has(id))
  const elsewhere = left.filter((spaces) => !spaces.some((id) => leftOut.has(id))).length
  return (
    <footer className="flex flex-col gap-1 border-t pt-3 text-sm text-muted-foreground" data-testid="page-foot">
      {inner.length > 0 && (
        <p data-testid="page-foot-inside">
          {alsoInside(space.name)}{" "}
          {inner.map(({ id }, index) => (
            <Fragment key={id}>
              {index > 0 && ", "}
              <Link to={pageAddress(page, id)} search={list ?? {}} className={LINK}>{countIn(counts.get(id)!, spaceLabel(view, id) ?? "")}</Link>
            </Fragment>
          ))}
        </p>
      )}
      {elsewhere > 0 && <p><Link to={pageAddress(page, null)} search={list ?? {}} className={LINK} data-testid="page-foot-elsewhere">{moreElsewhere(elsewhere)}</Link></p>}
    </footer>
  )
}
