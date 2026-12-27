import { useEffect, useState, type ReactNode } from "react"
import { FolderInputIcon, PlusIcon, Share2Icon, UnlinkIcon } from "lucide-react"

import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { AddItemsDialog, MoveItemDialog, ShareItemDialog, StopSharingDialog } from "#web/spaces/item-dialogs"
import { LoadFailed } from "#web/spaces/parts"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import type { LinkedNode } from "@/nodes/api"
import { PLACE_SEPARATOR } from "@/projects/api"
import { GENERAL, ITEM_KINDS, type ItemKind, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { byName, isMovable, itemKey, spaceOf, staysHere } from "@/spaces/model"
import {
  ACCESS_NAMES,
  ADD_ITEMS,
  BELONGS_HERE,
  belongsTo,
  COMPUTERS_AWAY,
  CONTENTS_FAILED,
  HOLDS_NOTHING,
  KIND_NAMES,
  moreFor,
  MOVE_ITEM,
  ON_THIS_MACHINE,
  READING_CONTENTS,
  SHARE_ITEM,
  SHARED_HERE,
  sharedWith,
  STOP_SHARING,
} from "@/spaces/text"
import { followsSpaces, linkedMachines, remoteMachines, useApp } from "@/store"

const isUnnamed = ({ kind, name }: SpaceItem) => kind === "computer" && name === ""

/** Every item, once they are read. The hub knows a computer of a linked machine only once it was moved or shared, and then by
 * its id alone. So the machine tells its name, and one that the hub does not know is in General while its machine follows
 * these spaces. A computer that no machine lists has no name. */
function useItems(): SpaceItem[] | null {
  const items = useApp((state) => state.spaceItems)?.items ?? null
  const computers = useApp((state) => state.computers)
  const watchComputers = useApp((state) => state.watchComputers)
  const nodes = { nodeListing: useApp((state) => state.nodeListing) }
  const machines = remoteMachines(nodes)
  const online = linkedMachines(nodes).map(({ id }) => id)
  useEffect(() => {
    const watches = online.map((id) => watchComputers(id))
    return () => watches.forEach((end) => end())
  }, [watchComputers, online.join()])
  if (items === null) return null
  const listed = ({ id, label }: LinkedNode) =>
    (computers[id]?.listing ?? []).map((computer): SpaceItem => ({ kind: "computer", item: computer.id, name: computer.name, detail: label, home: GENERAL, shared: [] }))
  const named = new Map(machines.flatMap(listed).map(({ item, name, detail }) => [item, { name, detail }]))
  const known = new Set(items.map(itemKey))
  const unplaced = machines.filter(({ id }) => followsSpaces(nodes, id)).flatMap(listed).filter((item) => !known.has(itemKey(item)))
  return byName([...items.map((item) => (isUnnamed(item) ? { ...item, ...named.get(item.item) } : item)), ...unplaced])
}

function Item({ item, note, actions }: { item: SpaceItem; note?: string; actions: RowAction[] }) {
  return (
    <li className="flex items-start gap-2 py-1" data-testid="space-item" data-item={itemKey(item)}>
      <div className="flex min-w-0 flex-1 flex-col gap-0.5 py-1">
        <p className="wrap-anywhere">{item.name}</p>
        {item.detail !== "" && <p className="text-xs wrap-anywhere text-muted-foreground">{item.detail}</p>}
        {note && <p className="text-xs wrap-anywhere text-muted-foreground" data-testid="space-item-note">{note}</p>}
      </div>
      {actions.length > 0 && <RowMenu label={moreFor(item.name)} actions={actions} testId="space-item-more" />}
    </li>
  )
}

function ItemList({ title, children }: { title: string; children: ReactNode[] }) {
  return children.length > 0 && (
    <section aria-label={title}>
      <h4 className="pt-1 text-xs text-muted-foreground">{title}</h4>
      <ul>{children}</ul>
    </section>
  )
}

type Question = "move" | "share" | "stop"

/** What belongs to `space` and what others share with it, by kind, but for what has no name. A machine that a hub manages
 * still decides over the items that stay on it. */
export function ContentsTab({ view, space }: { view: SpacesView; space: SpaceView }) {
  const items = useItems()
  const keepFocus = useKeptFocus()
  const failed = useApp((state) => state.spaceItemsError !== null)
  const reread = useApp((state) => state.refreshSpaceItems)
  const [adding, setAdding] = useState(false)
  const [asked, setAsked] = useState<{ question: Question; item: string } | null>(null)
  const about = items?.find((item) => itemKey(item) === asked?.item)
  const close = () => setAsked(null)
  const isHere = (item: SpaceItem) => item.home === space.id || item.shared.some((share) => share.space === space.id)
  const canChange = (kind: ItemKind) => view.managed_by === null || staysHere(kind)
  const named = items?.filter((item) => !isUnnamed(item)) ?? []
  const here = named.filter(isHere)
  const elsewhere = named.filter((item) => item.home !== space.id && canChange(item.kind))
  const pathOf = (id: string) => spaceOf(view, id)?.path ?? ""
  const asks = (question: Question, item: SpaceItem) => ({ movesFocus: true, onSelect: () => setAsked({ question, item: itemKey(item) }) })
  const own = (item: SpaceItem) => (
    <Item
      key={itemKey(item)}
      item={item}
      note={item.shared.length > 0 ? sharedWith(item.shared.map((share) => pathOf(share.space))) : undefined}
      actions={canChange(item.kind) ? [
        ...(isMovable(item.kind) ? [{ label: MOVE_ITEM, icon: FolderInputIcon, ...asks("move", item) }] : []),
        { label: SHARE_ITEM, icon: Share2Icon, ...asks("share", item) },
      ] : []}
    />
  )
  const shared = (item: SpaceItem) => {
    const access = item.shared.find((share) => share.space === space.id)?.access
    return (
      <Item
        key={itemKey(item)}
        item={item}
        note={[belongsTo(pathOf(item.home)), access === "read" && ACCESS_NAMES.read.toLowerCase()].filter(Boolean).join(PLACE_SEPARATOR)}
        actions={canChange(item.kind) ? [{ label: STOP_SHARING, icon: UnlinkIcon, ...asks("stop", item) }] : []}
      />
    )
  }
  return (
    <div className="flex flex-col gap-2" onFocus={keepFocus} data-testid="space-contents">
      {failed && <LoadFailed retry={() => void reread()} data-testid="space-contents-failed">{CONTENTS_FAILED}</LoadFailed>}
      {items === null && !failed && <p role="status" className="text-muted-foreground">{READING_CONTENTS}</p>}
      {items !== null && (
        <div className="flex flex-wrap items-center gap-2">
          {here.length === 0 && <p className="text-muted-foreground" data-testid="space-contents-none">{items.some(isHere) ? COMPUTERS_AWAY : HOLDS_NOTHING}</p>}
          {elsewhere.length > 0 && (
            <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" onClick={() => setAdding(true)} data-testid="space-add-start">
              <PlusIcon aria-hidden />
              {ADD_ITEMS}
            </Button>
          )}
        </div>
      )}
      <ul className="flex flex-col divide-y">
        {ITEM_KINDS.map((kind) => {
          const some = here.filter((item) => item.kind === kind)
          return some.length > 0 && (
            <li key={kind} className="grid gap-x-3 py-2 sm:grid-cols-[9.5rem_minmax(0,1fr)]" data-testid="space-kind" data-kind={kind}>
              <div className="py-1">
                <h3 className="font-medium">{KIND_NAMES[kind]}</h3>
                {staysHere(kind) && <p className="text-xs text-muted-foreground">{ON_THIS_MACHINE}</p>}
              </div>
              <div className="flex min-w-0 flex-col">
                <ItemList title={BELONGS_HERE}>{some.filter((item) => item.home === space.id).map(own)}</ItemList>
                <ItemList title={SHARED_HERE}>{some.filter((item) => item.home !== space.id).map(shared)}</ItemList>
              </div>
            </li>
          )
        })}
      </ul>
      {adding && <AddItemsDialog view={view} space={space} items={elsewhere} close={() => setAdding(false)} />}
      {about && asked?.question === "move" && <MoveItemDialog view={view} item={about} close={close} />}
      {about && asked?.question === "share" && <ShareItemDialog view={view} item={about} close={close} />}
      {about && asked?.question === "stop" && <StopSharingDialog space={space} item={about} close={close} />}
    </div>
  )
}
