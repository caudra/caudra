import { DEFAULT_COLLECTION, HUB_MEMORY, MAX_BULK_ITEMS, type MemoryCatalog, type MemoryClient, type MemoryCollection, type MemoryCollectionDetail } from "@/memory/api"

const CHANGED = "The collection or its notes changed. Review the move again."

type Client = Pick<MemoryClient, "placement" | "collection" | "collections" | "remove" | "bulk" | "reviewMove">
export interface Destination { collection: MemoryCollection; project: string; label: string }
export interface DeletePlan { catalog: string; source: MemoryCollectionDetail; target: MemoryCollectionDetail; project: string; token: string; collisions: string[] }

/** Use the server's visible checkout IDs. A local state directory name and a registry project ID are not interchangeable. */
export async function destinations(client: Client, catalog: MemoryCatalog, source: MemoryCollection, signal: AbortSignal): Promise<Destination[]> {
  const { projects } = await client.placement(HUB_MEMORY, source.id, null, signal)
  if (!projects.length) return []
  const candidates = catalog.collections.filter((c) => c.id !== source.id && !c.mirrored_from)
  return (await Promise.all(candidates.map(async (collection) => {
    const target = await client.placement(HUB_MEMORY, collection.id, null, signal)
    return projects.filter((project) => target.projects.some(({ id }) => id === project.id)).map(({ id: project, label }) => ({ collection, project, label }))
  }))).flat()
}

const snapshots = (collection: MemoryCollectionDetail) => collection.notes
  .map(({ name, revision }) => ({ collection: collection.id, name, revision }))
  .sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)
const same = (left: MemoryCollection, right: MemoryCollection) => !!left.generation && left.generation === right.generation && left.id === right.id && left.revision === right.revision

export async function previewDelete(client: Client, revision: string, from: MemoryCollection, to: Destination): Promise<DeletePlan> {
  const { source, target, token } = await client.reviewMove(from.id, to.collection.id, to.project)
  if (source.id === target.id || source.id === DEFAULT_COLLECTION || source.kind !== "shared" || source.mirrored_from || target.mirrored_from ||
    !same(source, from) || !same(target, to.collection) || source.notes.length !== source.note_count) throw new Error(CHANGED)
  const names = new Set(target.notes.map((note) => note.name))
  return { source, target, catalog: revision, project: to.project, token, collisions: snapshots(source).map(({ name }) => name).filter((name) => names.has(name)) }
}

export async function moveThenDelete(client: Client, plan: DeletePlan) {
  const { source, target, project, catalog } = plan
  if (plan.collisions.length) throw new Error("Resolve the name collisions before moving these notes.")
  const [current, destination, sourceProjects, targetProjects, latest] = await Promise.all([
    client.collection(HUB_MEMORY, source.id), client.collection(HUB_MEMORY, target.id),
    client.placement(HUB_MEMORY, source.id, null), client.placement(HUB_MEMORY, target.id, null), client.collections(HUB_MEMORY),
  ])
  const items = snapshots(source)
  const held = new Set(destination.notes.map(({ name }) => name))
  const live = new Map(current.notes.map(({ name, revision }) => [name, revision]))
  const visible = [sourceProjects, targetProjects].every(({ projects }) => projects.some(({ id }) => id === project))
  if (!visible || latest.revision !== catalog || !same(target, destination) || !same(source, current) ||
    live.size !== items.length || items.some(({ name, revision }) => live.get(name) !== revision || held.has(name))) throw new Error(CHANGED)
  // Only a complete, one-to-one acknowledgement permits another batch or the final DELETE.
  for (let start = 0; start < items.length; start += MAX_BULK_ITEMS) {
    const batch = items.slice(start, start + MAX_BULK_ITEMS)
    const results = await client.bulk(HUB_MEMORY, catalog, { action: "move", to: target.id, items: batch, review: { project, token: plan.token } })
    const remaining = new Set(batch.map(({ name }) => name))
    if (results.length !== batch.length || !results.every((result) => result.collection === source.id && result.outcome === "moved" && remaining.delete(result.name))) {
      throw new Error("Not all reviewed notes moved. Check both collections before trying again.")
    }
  }
  const after = await client.collection(HUB_MEMORY, source.id)
  if (!same(source, after) || !source.generation || after.notes.length || after.note_count) throw new Error(CHANGED)
  await client.remove(source.id, source.revision, false, source.generation)
}
