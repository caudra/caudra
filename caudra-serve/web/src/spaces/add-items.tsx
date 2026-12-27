import { useShallow } from "zustand/react/shallow"

import { AddItemsDialog } from "#web/spaces/item-dialogs"
import { useHeld } from "#web/spaces/page-scope"
import { useWatchedComputers } from "@/headless/use-computers"
import type { SpaceItem, SpacesView, SpaceView } from "@/spaces/api"
import { byName, staysHere } from "@/spaces/model"
import { linkedMachines, remoteMachines, useApp } from "@/store"

/** Every item that has a name. Only its machine names a linked computer, so one that no machine lists is left out. */
function useNamedItems(): SpaceItem[] {
  const { itemOf } = useHeld()
  const items = useApp((state) => state.spaceItems)?.items ?? []
  const listed = useApp(useShallow((state) => remoteMachines(state).flatMap(({ id }) => (state.computers[id]?.listing ?? []).map((computer) => computer.id))))
  useWatchedComputers(useApp(useShallow((state) => linkedMachines(state).map(({ id }) => id))))
  const others = items.filter(({ kind, item, name }) => kind !== "computer" || (name !== "" && !listed.includes(item)))
  return byName([...others, ...listed.flatMap((id) => itemOf("computer", id) ?? [])])
}

/** Moves things of other spaces into `space` or shares them with it. A machine that a hub manages decides only over the
 * things that stay on it. */
export function AddItems({ view, space, close }: { view: SpacesView; space: SpaceView; close: () => void }) {
  const items = useNamedItems().filter(({ kind, home }) => home !== space.id && (view.managed_by === null || staysHere(kind)))
  return <AddItemsDialog view={view} space={space} items={items} close={close} />
}
