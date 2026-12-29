import { useState, type ReactNode } from "react"
import { FolderInputIcon, PlusIcon, Share2Icon, UnlinkIcon } from "lucide-react"

import { SearchBox } from "#web/bulk/grouped-choices"
import { Notice } from "#web/components/surfaces/notice"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Checkbox } from "#web/components/ui/checkbox"
import { Choice, Group, ItemChecks, SpaceSelect } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { ALL_SPACES, ITEM_KINDS, type Access, type ItemKind, type ItemRef, type SpaceId, type SpaceItem, type SpacesView, type SpaceView, type Written } from "@/spaces/api"
import { isMovable, isReadable, proposedAccess, spaceOf, tickOf } from "@/spaces/model"
import {
  ACCESS,
  ACCESS_NAMES,
  ADD,
  ADD_WAYS,
  addTitle,
  ITS_SESSIONS_COME,
  KIND_NAMES,
  MOVE,
  MOVE_OR_SHARE,
  movedItems,
  moveItemTitle,
  NO_ITEM,
  NOTHING_TO_ADD,
  notReadOnly,
  SEARCH_ITEMS,
  SHARE,
  sharedItems,
  shareItemTitle,
  SHARES_BROWSER,
  STOP_SHARING,
  stoppedSharing,
  stopSharingTitle,
  THEIR_SESSIONS_COME,
} from "@/spaces/text"

const FIELDS = ["items"]
const refOf = ({ kind, item }: ItemRef): ItemRef => ({ kind, item })
/** The change to offer an undo of, or null as soon as a topic or a saved secret is among `items`, as the server refuses to
 * undo those. */
const undoable = (items: ItemRef[], { change }: Written) => (items.every(({ kind }) => isMovable(kind)) ? change : null)

/** What of `items` has every word of `query` in its name, its detail, its kind or the space it is in. */
function matching(view: SpacesView, items: SpaceItem[], query: string) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return items.filter(({ name, detail, kind, home }) => {
    const text = `${name} ${detail} ${KIND_NAMES[kind]} ${spaceOf(view, home)?.path ?? ""}`.toLowerCase()
    return words.every((word) => text.includes(word))
  })
}

interface ItemDialogProps {
  view: SpacesView
  item: SpaceItem
  close: () => void
}

export function MoveItemDialog({ view, item, close }: ItemDialogProps) {
  const said = useSaidSaved()
  const [chosen, setChosen] = useState<SpaceId>()
  const others = view.spaces.filter(({ id }) => id !== ALL_SPACES && id !== item.home)
  const into = others.find(({ id }) => id === chosen)
  const review = useReviewedEdit(
    into === undefined ? null : { kind: "hold", id: into.id, items: [refOf(item)], access: "home" },
    ({ change }) => said(movedItems([item.name], into?.name ?? ""), change),
    close,
    item.home,
  )
  const title = moveItemTitle(item.name)
  return (
    <ReviewedDialog title={title} action={MOVE} icon={FolderInputIcon} review={review} fields={FIELDS} close={close} testId="space-item-move">
      <SpaceSelect label={title} hideLabel value={into?.id} onChange={setChosen} spaces={others} hint={item.kind === "project" ? ITS_SESSIONS_COME : undefined} problem={problemAt(review, "items")} testId="space-item-into" />
    </ReviewedDialog>
  )
}

export function ShareItemDialog({ view, item, close }: ItemDialogProps) {
  const said = useSaidSaved()
  const [chosen, setChosen] = useState<SpaceId>()
  const [access, setAccess] = useState<Access>(proposedAccess([item]))
  const others = view.spaces.filter(({ id }) => id !== ALL_SPACES && id !== item.home && !item.shared.some((share) => share.space === id && share.access === access))
  const into = others.find(({ id }) => id === chosen)
  const review = useReviewedEdit(
    into === undefined ? null : { kind: "hold", id: into.id, items: [refOf(item)], access },
    (written) => said(sharedItems([item.name], into?.name ?? ""), undoable([item], written)),
    close,
    [item.home, item.shared],
  )
  const title = shareItemTitle(item.name)
  return (
    <ReviewedDialog title={title} action={SHARE} icon={Share2Icon} review={review} fields={FIELDS} close={close} testId="space-item-share">
      <SpaceSelect label={title} hideLabel value={into?.id} onChange={setChosen} spaces={others} problem={problemAt(review, "items")} testId="space-item-into" />
      {isReadable(item.kind) && <Choice label={ACCESS} value={access} choices={ACCESS_NAMES} onChange={setAccess} testId="space-item-access" />}
      {item.kind === "project" && <Notice tone="warning" data-testid="space-shares-browser">{SHARES_BROWSER}</Notice>}
    </ReviewedDialog>
  )
}

export function StopSharingDialog({ space, item, close }: Omit<ItemDialogProps, "view"> & { space: SpaceView }) {
  const said = useSaidSaved()
  const review = useReviewedEdit(
    { kind: "hold", id: space.id, items: [refOf(item)], access: null },
    (written) => said(stoppedSharing(item.name, space.name), undoable([item], written)),
    close,
    [space.name, item.shared],
  )
  return <ReviewedDialog title={stopSharingTitle(item.name, space.name)} action={STOP_SHARING} icon={UnlinkIcon} review={review} close={close} testId="space-item-stop" />
}

/** Moves some of `items`, which live elsewhere, into `space` or shares them with it, all in one change. They are null until
 * they are read, and `children` say how that goes. */
export function AddItemsDialog({ view, space, items, close, children }: { view: SpacesView; space: SpaceView; items: SpaceItem[] | null; close: () => void; children: ReactNode }) {
  const said = useSaidSaved()
  const [way, setWay] = useState<keyof typeof ADD_WAYS>("move")
  const [checked, setChecked] = useState<string[]>([])
  const [query, setQuery] = useState("")
  const [asked, setAsked] = useState<Access | null>(null)
  const offered = items?.filter(({ kind, shared }) => (way === "move" ? isMovable(kind) : !shared.some((share) => share.space === space.id))) ?? []
  const shown = matching(view, offered, query)
  const ticked = offered.filter((item) => checked.includes(tickOf(item)))
  const access = asked ?? (ticked.every(({ kind }) => isReadable(kind)) ? proposedAccess(ticked) : "use")
  const isOff = (kind: ItemKind) => way === "share" && access === "read" && !isReadable(kind)
  const chosen = ticked.filter(({ kind }) => !isOff(kind))
  const review = useReviewedEdit(
    chosen.length === 0 ? null : { kind: "hold", id: space.id, items: chosen.map(refOf), access: way === "move" ? "home" : access },
    (written) => {
      const names = chosen.map(({ name }) => name)
      said(way === "move" ? movedItems(names, space.name) : sharedItems(names, space.name), undoable(chosen, written))
    },
    close,
    space.name,
  )
  return (
    <ReviewedDialog title={addTitle(space.name)} action={ADD} icon={PlusIcon} review={review} fill close={close} testId="space-add">
      <div className="flex flex-wrap gap-2">
        <Choice label={MOVE_OR_SHARE} value={way} choices={ADD_WAYS} onChange={setWay} testId="space-add-way" />
        {way === "share" && <Choice label={ACCESS} value={access} choices={ACCESS_NAMES} off={chosen.every(({ kind }) => isReadable(kind)) ? undefined : "read"} onChange={setAsked} testId="space-item-access" />}
      </div>
      {children}
      {items !== null && offered.length === 0 && <p className="text-muted-foreground">{NOTHING_TO_ADD[way]}</p>}
      {offered.length > 0 && (
        <StickyStack
          className="-mx-4 -mb-2 px-4 pb-2"
          header={<SearchBox label={SEARCH_ITEMS} value={query} onChange={setQuery} testId="space-add-search" />}
          onKeyDown={(event) => { if (event.key === "Enter") event.preventDefault() }}
        >
          {shown.length === 0 && <p className="text-muted-foreground">{NO_ITEM}</p>}
          {ITEM_KINDS.map((kind) => {
            const some = shown.filter((item) => item.kind === kind)
            const ticks = some.map(tickOf)
            const on = ticks.filter((tick) => checked.includes(tick)).length
            return some.length > 0 && (
              <Group
                key={kind}
                title={KIND_NAMES[kind]}
                box={
                  <Checkbox
                    checked={!isOff(kind) && on > 0 && (on === ticks.length || "indeterminate")}
                    disabled={isOff(kind)}
                    onCheckedChange={(all) => setChecked([...checked.filter((tick) => !ticks.includes(tick)), ...(all === true ? ticks : [])])}
                    data-testid="space-kind-check"
                    data-kind={kind}
                  />
                }
              >
                {kind === "project" && <p className="text-xs text-muted-foreground">{way === "move" ? THEIR_SESSIONS_COME : SHARES_BROWSER}</p>}
                {isOff(kind) && <p className="text-xs text-muted-foreground">{notReadOnly(kind)}</p>}
                <ItemChecks view={view} items={some} among={offered} checked={checked} disabled={isOff(kind)} onChange={setChecked} />
              </Group>
            )
          })}
        </StickyStack>
      )}
    </ReviewedDialog>
  )
}
