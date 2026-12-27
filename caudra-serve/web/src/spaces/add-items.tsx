import { useEffect } from "react"

import { AddItemsDialog } from "#web/spaces/item-dialogs"
import type { LinkedNode } from "@/nodes/api"
import { GENERAL, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import { byName, itemKey, staysHere } from "@/spaces/model"
import { followsSpaces, linkedMachines, remoteMachines, useApp } from "@/store"

const isUnnamed = ({ kind, name }: SpaceItem) => kind === "computer" && name === ""

/** Every item that has a name. The hub knows a computer of a linked machine only once it was moved or shared, and then by
 * its id alone. So the machine tells its name, and one that the hub does not know is in General while its machine follows
 * these spaces. */
function useNamedItems(): SpaceItem[] {
  const items = useApp((state) => state.spaceItems)?.items ?? []
  const computers = useApp((state) => state.computers)
  const watchComputers = useApp((state) => state.watchComputers)
  const nodes = { nodeListing: useApp((state) => state.nodeListing) }
  const machines = remoteMachines(nodes)
  const online = linkedMachines(nodes).map(({ id }) => id)
  useEffect(() => {
    const watches = online.map((id) => watchComputers(id))
    return () => watches.forEach((end) => end())
  }, [watchComputers, online.join()])
  const listed = ({ id, label }: LinkedNode) =>
    (computers[id]?.listing ?? []).map((computer): SpaceItem => ({ kind: "computer", item: computer.id, name: computer.name, detail: label, home: GENERAL, shared: [] }))
  const named = new Map(machines.flatMap(listed).map(({ item, name, detail }) => [item, { name, detail }]))
  const known = new Set(items.map(itemKey))
  const unplaced = machines.filter(({ id }) => followsSpaces(nodes, id)).flatMap(listed).filter((item) => !known.has(itemKey(item)))
  return byName([...items.map((item) => (isUnnamed(item) ? { ...item, ...named.get(item.item) } : item)), ...unplaced].filter((item) => !isUnnamed(item)))
}

/** Moves things of other spaces into `space` or shares them with it. A machine that a hub manages decides only over the
 * things that stay on it. */
export function AddItems({ view, space, close }: { view: SpacesView; space: SpaceView; close: () => void }) {
  const items = useNamedItems().filter(({ kind, home }) => home !== space.id && (view.managed_by === null || staysHere(kind)))
  return <AddItemsDialog view={view} space={space} items={items} close={close} />
}
