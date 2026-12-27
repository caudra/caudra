import { Fragment, useState, type ReactNode } from "react"
import { Link, useRouterState } from "@tanstack/react-router"
import { FolderInputIcon, LayersIcon, Share2Icon, UnlinkIcon } from "lucide-react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import type { RowAction } from "#web/components/surfaces/list-card"
import { MoveItemDialog, ShareItemDialog, StopSharingDialog } from "#web/spaces/item-dialogs"
import { SpaceSelect } from "#web/spaces/parts"
import { openList, pageAddress, usePageSpace, usePickedSpace, useSpaceAddress } from "#web/spaces/space-pages"
import { pathText } from "#web/spaces/switch"
import { inSpace } from "@/env/text"
import { PLACE_SEPARATOR } from "@/projects/api"
import { ALL_SPACES, GENERAL, type Access, type ItemKind, type SpaceId, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { divided, isMovable, itemKey, spaceOf, within } from "@/spaces/model"
import { pickedSpaces } from "@/spaces/scope"
import { countText, MOVE_ITEM, SHARE_ITEM, sharedWith, spaceLabel, STOP_SHARING } from "@/spaces/text"
import { useApp } from "@/store"

const ACCESS_SAID: Record<Access, string> = { use: "can use", read: "read only" }
const IN_OTHER_SPACES = "more in other spaces"
const SPACE = "Space"
export const LINK = "text-foreground underline decoration-muted-foreground/50 underline-offset-2 hover:decoration-current focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:inline-flex pointer-coarse:min-h-11 pointer-coarse:items-center"

/** What a list holds: the things of one space with those others share with it, or the things of every space. */
export interface Held {
  /** Null while there is only General, as nothing names a space then. */
  view: SpacesView | null
  /** The space of the list, null for every space. */
  space: SpaceView | null
  itemOf: (kind: ItemKind, id: string) => SpaceItem | undefined
  /** Whether the list has the thing `id`. */
  shows: (kind: ItemKind, id: string) => boolean
  /** Whether the thing `id` lives in another space, which shares it with this one. */
  sharedIn: (kind: ItemKind, id: string) => boolean
  /** Those of `all` that the list has, the ones of the space itself first. */
  pick: <T>(kind: ItemKind, all: readonly T[], idOf: (thing: T) => string) => T[]
}

const isIn = (space: SpaceId, item: SpaceItem | undefined) => (item?.home ?? GENERAL) === space || (item?.shared.some((share) => share.space === space) ?? false)

/** What the open page lists, or what the sidebar does, which goes by the picked space. */
export function useHeld(at: "page" | "sidebar" = "page"): Held {
  const view = useApp(({ spaces }) => (spaces !== null && divided(spaces) ? spaces : null))
  const shown = usePageSpace()
  const picked = useApp((state) => state.space)
  const space = at === "page" ? shown : ((view && picked !== null && spaceOf(view, picked)) || null)
  const items = useApp((state) => state.spaceItems?.items)
  const itemOf = (kind: ItemKind, id: string) => items?.find((item) => item.kind === kind && item.item === id)
  const shows = (kind: ItemKind, id: string) => space === null || isIn(space.id, itemOf(kind, id))
  const sharedIn = (kind: ItemKind, id: string) => itemOf(kind, id)?.shared.some((share) => share.space === space?.id) === true
  return {
    view, space, itemOf, shows, sharedIn,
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
  const items = useApp((state) => state.spaceItems?.items)
  const picked = pickedSpaces({ space, spaces })
  return (id) => {
    const item = items?.find((known) => known.kind === kind && known.item === id)
    return picked === null || [item?.home ?? GENERAL, ...(item?.shared ?? []).map((share) => share.space)].some((held) => picked.has(held))
  }
}

/** The space a new thing of the open page goes to: the one the page shows, or what its field picks on a page of every space.
 * `move` picks another one, and `title` names it on the page of one space. */
export function useNewHome(hint?: string): { into: SpaceId; move: (space: SpaceId) => void; field: ReactNode; title: (words: string) => string } {
  const { view, space } = useHeld()
  const [picked, setPicked] = useState<SpaceId | null>(null)
  const into = picked ?? space?.id ?? GENERAL
  const home = view && space && spaceOf(view, into)
  return {
    into,
    move: setPicked,
    title: (words) => inSpace(words, view && home ? pathText(view, home) : null),
    field: view !== null && space === null && (
      <SpaceSelect label={SPACE} hint={hint} value={into} onChange={setPicked} spaces={view.spaces.filter(({ id }) => id !== ALL_SPACES)} problem={null} testId="new-thing-space" />
    ),
  }
}

/** Where a thing in a list is from: its space on a page of every space, and on a page of one the space that shares it or
 * the ones it is shared with. */
export function ItemPlace({ kind, id }: { kind: ItemKind; id: string }) {
  const { view, space, itemOf } = useHeld()
  const item = itemOf(kind, id)
  if (view === null || item === undefined) return null
  const label = (of: SpaceId) => spaceLabel(view, of) ?? ""
  const home = spaceOf(view, item.home)
  const share = space && item.shared.find((known) => known.space === space.id)
  const others = item.shared.length > 0 ? sharedWith(item.shared.map((known) => label(known.space))) : null
  const title = home && pathText(view, home)
  if (share) return <StatusPill size="sm" icon={Share2Icon} label={`From ${label(item.home)}, ${ACCESS_SAID[share.access]}`} title={title} data-testid="item-place" />
  if (space === null) return <StatusPill size="sm" icon={LayersIcon} label={[label(item.home), others?.replace("Shared", "shared")].filter(Boolean).join(", ")} title={title} data-testid="item-place" />
  return others && <StatusPill size="sm" icon={Share2Icon} label={others} data-testid="item-place" />
}

type Question = { ask: "move" | "share"; item: string } | { ask: "stop"; item: string; space: SpaceId }

/** What the menu of a row offers to do with the space of its thing, and the dialogs for it, which the page shows once. */
export function useItemMenu(at?: "page" | "sidebar"): { actions: (kind: ItemKind, id: string) => RowAction[]; dialogs: ReactNode } {
  const { view, space, itemOf, sharedIn } = useHeld(at)
  const [asked, setAsked] = useState<Question | null>(null)
  const about = useApp((state) => state.spaceItems?.items.find((item) => itemKey(item) === asked?.item))
  const close = () => setAsked(null)
  const actions = (kind: ItemKind, id: string): RowAction[] => {
    const item = itemOf(kind, id)
    if (view === null || item === undefined) return []
    const key = itemKey(item)
    const stop = (from: SpaceId, label: string): RowAction => ({ label, icon: UnlinkIcon, movesFocus: true, onSelect: () => setAsked({ ask: "stop", item: key, space: from }), testId: "item-stop-sharing" })
    if (space !== null && sharedIn(kind, id)) return [stop(space.id, STOP_SHARING)]
    return [
      ...(isMovable(kind) ? [{ label: MOVE_ITEM, icon: FolderInputIcon, movesFocus: true, onSelect: () => setAsked({ ask: "move", item: key }), testId: "item-move" }] : []),
      { label: SHARE_ITEM, icon: Share2Icon, movesFocus: true, onSelect: () => setAsked({ ask: "share", item: key }), testId: "item-share" },
      ...item.shared.map((share) => stop(share.space, `${STOP_SHARING} with ${spaceLabel(view, share.space)}`)),
    ]
  }
  const from = asked?.ask === "stop" && view !== null ? spaceOf(view, asked.space) : undefined
  return {
    actions,
    dialogs: view && about && (
      <>
        {asked?.ask === "move" && <MoveItemDialog view={view} item={about} close={close} />}
        {asked?.ask === "share" && <ShareItemDialog view={view} item={about} close={close} />}
        {from && <StopSharingDialog space={from} item={about} close={close} />}
      </>
    ),
  }
}

/** What the page of a space leaves out: the things of the spaces in it, and those of all others. Each number leads there.
 * `among` tells which things the page would list, where that is not every one of its kinds. */
export function PageFoot({ kinds, among }: { kinds: ItemKind[]; among?: ReadonlySet<string> }) {
  const { view, space } = useHeld()
  const address = useSpaceAddress()
  const page = address?.page
  const list = useRouterState({ select: (state) => address && openList(address, state.location.search), structuralSharing: true })
  const items = useApp((state) => state.spaceItems?.items)
  if (view === null || space === null || !page || !items) return null
  const inside = within(view, space.id)
  const left = items.filter((item) => kinds.includes(item.kind) && (among?.has(item.item) ?? true) && !isIn(space.id, item))
  const inner = view.spaces.filter(({ id }) => id !== space.id && inside.has(id)).map((held) => ({ held, count: left.filter(({ home }) => home === held.id).length })).filter(({ count }) => count > 0)
  const elsewhere = left.filter(({ home }) => !inside.has(home)).length
  if (inner.length === 0 && elsewhere === 0) return null
  return (
    <footer className="flex flex-col gap-1 border-t pt-3 text-sm text-muted-foreground" data-testid="page-foot">
      {inner.length > 0 && (
        <p data-testid="page-foot-inside">
          {`Also inside ${space.name}: `}
          {inner.map(({ held, count }, index) => (
            <Fragment key={held.id}>
              {index > 0 && ", "}
              <Link to={pageAddress(page, held.id)} search={list ?? {}} className={LINK}>{`${countText(count)} in ${spaceLabel(view, held.id)}`}</Link>
            </Fragment>
          ))}
        </p>
      )}
      {elsewhere > 0 && <p><Link to={pageAddress(page, null)} search={list ?? {}} className={LINK} data-testid="page-foot-elsewhere">{`${countText(elsewhere)} ${IN_OTHER_SPACES}`}</Link></p>}
    </footer>
  )
}

/** `parts` in one line, without the ones that are missing. */
export const inOneLine = (...parts: (string | false | null | undefined)[]) => parts.filter(Boolean).join(PLACE_SEPARATOR)
