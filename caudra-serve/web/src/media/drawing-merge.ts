import type { newElementWith, reconcileElements, restoreElements } from "@excalidraw/excalidraw"
import type { RemoteExcalidrawElement } from "@excalidraw/excalidraw/data/reconcile"
import type { OrderedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { AppState } from "@excalidraw/excalidraw/types"

/** The fields of an element a merge reads. */
export interface Versioned {
  id: string
  version: number
  versionNonce: number
  isDeleted?: boolean
}

/** The fields by which an element names another it is bound to, labels, or sits in. */
export interface Linked extends Versioned {
  startBinding?: { elementId: string } | null
  endBinding?: { elementId: string } | null
  boundElements?: readonly { id: string }[] | null
  containerId?: string | null
  frameId?: string | null
}

/** The package's functions a merge runs. */
export interface MergePackage {
  restoreElements: typeof restoreElements
  reconcileElements: typeof reconcileElements
  newElementWith: typeof newElementWith
}

/** What the agent's version of a drawing did to the version the editor's edits build on: the ids of
 * the elements that version shows, of those the agent's changed or added, and of those it deleted. */
export interface AgentChanges {
  base: ReadonlySet<string>
  changed: ReadonlySet<string>
  deleted: ReadonlySet<string>
}

/** The versions of the elements of `elements` by id. */
export function versionsOf(elements: readonly Versioned[]): Map<string, number> {
  return new Map(elements.map(({ id, version }) => [id, version]))
}

/** What the agent's elements `theirs`, as its file holds them, did to the drawing file `baseText`. */
export function agentChanges(baseText: string, theirs: readonly Partial<Versioned>[]): AgentChanges {
  const before = new Map(shownElements(baseText).map((element) => [element.id, element]))
  const changed = new Set<string>()
  const kept = new Set<string>()
  for (const { id, version, versionNonce, isDeleted } of theirs) {
    if (id === undefined || isDeleted) continue
    kept.add(id)
    const earlier = before.get(id)
    if (earlier === undefined || earlier.version !== version || earlier.versionNonce !== versionNonce) changed.add(id)
  }
  return { base: new Set(before.keys()), changed, deleted: new Set([...before.keys()].filter((id) => !kept.has(id))) }
}

/** The editor's elements `local` made ready for the package's reconcile to merge the agent's
 * restored elements `theirs` into them. An element the agent changed that the person left as it was
 * while the editor held the base version, as `synced` holds its version then, takes the agent's
 * change, though the editor gave it a later version as it opened the file. An element of the base
 * the agent's version leaves out is one the agent deleted, which `deleted` deletes one version on
 * so reconcile does not keep it. Any other element stays as the person left it, for reconcile to
 * weigh against the agent's by version. */
export function mergeable<E extends Versioned>(local: readonly E[], theirs: readonly E[], { base, changed }: AgentChanges, synced: ReadonlyMap<string, number>, deleted: (element: E) => E): E[] {
  const agent = new Map(theirs.map((element) => [element.id, element]))
  return local.map((element) => {
    const their = agent.get(element.id)
    if (their === undefined) return base.has(element.id) && !element.isDeleted ? deleted(element) : element
    return changed.has(element.id) && synced.get(element.id) === element.version ? their : element
  })
}

/** `synced` once the editor shows `merged`: each element it took from `theirs`, at the version and
 * nonce the agent's file holds, at that version. */
export function syncedAfter<E extends Versioned>(merged: readonly E[], theirs: readonly E[], synced: ReadonlyMap<string, number>): Map<string, number> {
  const agent = new Map(theirs.map((element) => [element.id, element]))
  const next = new Map(synced)
  for (const { id, version, versionNonce } of merged) {
    const their = agent.get(id)
    if (their?.version === version && their.versionNonce === versionNonce) next.set(id, version)
  }
  return next
}

/** The ids of the elements of `after` that are not in `before` at the same version and nonce. */
export function changedIds(before: readonly Versioned[], after: readonly Versioned[]): Set<string> {
  const earlier = new Map(before.map((element) => [element.id, element]))
  const changed = new Set<string>()
  for (const { id, version, versionNonce } of after) {
    const was = earlier.get(id)
    if (was?.version !== version || was.versionNonce !== versionNonce) changed.add(id)
  }
  return changed
}

/** What merging the agent's restored elements `theirs` into the editor's elements `local` shows,
 * readied as `mergeable` does: reconciled by version, bindings repaired, and each binding, label, or
 * frame a live element names of an element the merge deleted or lacks let go, so a save writes none. */
export function mergedElements(
  pin: MergePackage,
  local: readonly OrderedExcalidrawElement[],
  theirs: readonly OrderedExcalidrawElement[],
  changes: AgentChanges,
  synced: ReadonlyMap<string, number>,
  appState: AppState
): OrderedExcalidrawElement[] {
  const ready = mergeable(local, theirs, changes, synced, (element) => pin.newElementWith(element, { isDeleted: true }))
  const repaired = pin.restoreElements(pin.reconcileElements(ready, theirs as RemoteExcalidrawElement[], appState), null, { repairBindings: true })
  return unbound(repaired as readonly (OrderedExcalidrawElement & Linked)[], (element, fields) => pin.newElementWith(element, fields as never))
}

/** `elements` with what each live element names of an element that is deleted or missing let go: an
 * arrow's binding, a label's container, a frame, and the bound elements a shape lists, each element
 * that lets go through `updated`, which takes it one version on. */
export function unbound<E extends Linked>(elements: readonly E[], updated: (element: E, fields: Partial<Linked>) => E): E[] {
  const live = new Set(elements.filter(({ isDeleted }) => !isDeleted).map(({ id }) => id))
  const gone = (id: string | null | undefined) => typeof id === "string" && !live.has(id)
  return elements.map((element) => {
    if (element.isDeleted) return element
    const fields: Partial<Linked> = {}
    if (gone(element.startBinding?.elementId)) fields.startBinding = null
    if (gone(element.endBinding?.elementId)) fields.endBinding = null
    if (gone(element.containerId)) fields.containerId = null
    if (gone(element.frameId)) fields.frameId = null
    const bound = element.boundElements?.filter(({ id }) => live.has(id))
    if (bound && bound.length !== element.boundElements?.length) fields.boundElements = bound
    return Object.keys(fields).length === 0 ? element : updated(element, fields)
  })
}

function shownElements(text: string): Versioned[] {
  const elements: unknown = (JSON.parse(text) as { elements?: unknown }).elements
  return Array.isArray(elements) ? (elements as Versioned[]).filter((element) => typeof element?.id === "string" && !element.isDeleted) : []
}
