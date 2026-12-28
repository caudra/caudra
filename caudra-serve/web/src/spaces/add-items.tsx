import { useShallow } from "zustand/react/shallow"

import { AddItemsDialog } from "#web/spaces/item-dialogs"
import { useHeld, useReadItems } from "#web/spaces/page-scope"
import { LoadFailed } from "#web/spaces/parts"
import { useWatchedComputers } from "@/headless/use-computers"
import type { SpaceItem, SpacesView, SpaceView } from "@/spaces/api"
import { byName, staysHere } from "@/spaces/model"
import { CONTENTS_FAILED, READING_CONTENTS } from "@/spaces/text"
import { linkedMachines, remoteMachines, useApp } from "@/store"

/** Every item that has a name, or null until they are read. Only its machine names a linked computer, so one that no machine
 * lists is left out. */
function useNamedItems(): SpaceItem[] | null {
  const { itemOf } = useHeld()
  const items = useApp((state) => state.spaceItems)?.items
  const listed = useApp(useShallow((state) => remoteMachines(state).flatMap(({ id }) => (state.computers[id]?.listing ?? []).map((computer) => computer.id))))
  useWatchedComputers(useApp(useShallow((state) => linkedMachines(state).map(({ id }) => id))))
  if (!items) return null
  const others = items.filter(({ kind, item, name }) => kind !== "computer" || (name !== "" && !listed.includes(item)))
  return byName([...others, ...listed.flatMap((id) => itemOf("computer", id) ?? [])])
}

/** Moves things of other spaces into `space` or shares them with it. A machine that a hub manages decides only over the
 * things that stay on it. */
export function AddItems({ view, space, close }: { view: SpacesView; space: SpaceView; close: () => void }) {
  useReadItems()
  const failed = useApp((state) => state.spaceItemsError !== null)
  const reread = useApp((state) => state.refreshSpaceItems)
  const items = useNamedItems()?.filter(({ kind, home }) => home !== space.id && (view.managed_by === null || staysHere(kind))) ?? null
  return (
    <AddItemsDialog view={view} space={space} items={items} close={close}>
      {failed && <LoadFailed retry={() => void reread()} data-testid="space-add-failed">{CONTENTS_FAILED}</LoadFailed>}
      {!failed && items === null && <p role="status" className="text-muted-foreground">{READING_CONTENTS}</p>}
    </AddItemsDialog>
  )
}
