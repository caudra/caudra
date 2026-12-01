import { reconcileElements } from "@excalidraw/excalidraw"
import type { OrderedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import { describe, expect, test } from "bun:test"

import { agentChanges, changedIds, mergeable, syncedAfter, unbound, versionsOf, type Linked, type Versioned } from "./drawing-merge"

type Shape = Versioned & { x: number }

const BOX: Shape = { id: "box", version: 1, versionNonce: 10, x: 0 }
const ARROW: Shape = { id: "arrow", version: 1, versionNonce: 20, x: 100 }
const NOTE: Shape = { id: "note", version: 1, versionNonce: 30, x: 200 }
const MINE: Shape = { id: "mine", version: 2, versionNonce: 40, x: 300 }
/** The nonce a deletion gives, below each nonce above, so a tie it is in would go its way. */
const DELETION_NONCE = 1

const fileText = (elements: object[]) => JSON.stringify({ type: "excalidraw", version: 2, elements })
const deleted = (element: Shape): Shape => ({ ...element, isDeleted: true, version: element.version + 1, versionNonce: DELETION_NONCE })
const reconciled = (local: readonly Shape[], theirs: readonly Shape[]) =>
  reconcileElements(local as unknown as OrderedExcalidrawElement[], theirs as never, {} as never) as unknown as Shape[]

/** Merges `theirs` into the editor's `local` elements over the base file of `base`, as the editor
 * does, with the versions `synced` holds as the editor's while it held the base. */
function merged(base: Shape[], local: Shape[], theirs: Shape[], synced = versionsOf(base)): Shape[] {
  return reconciled(mergeable(local, theirs, agentChanges(fileText(base), theirs), synced, deleted), theirs)
}

const byId = (elements: readonly Shape[]) => Object.fromEntries(elements.map((element) => [element.id, element]))

describe("a merge of the agent's version", () => {
  test("deletes, one version on, an element of the base the agent left out, which reconcile would otherwise keep", () => {
    const shown = byId(merged([BOX, NOTE], [BOX, NOTE], [BOX]))
    expect(shown[NOTE.id]).toEqual({ ...NOTE, isDeleted: true, version: NOTE.version + 1, versionNonce: DELETION_NONCE })
    expect(byId(reconciled([BOX, NOTE], [BOX]))[NOTE.id].isDeleted, "reconcile alone keeps it").toBeUndefined()
  })

  test("deletes an element the agent left out though the person changed it", () => {
    const moved = { ...NOTE, x: 250, version: 5 }
    expect(byId(merged([BOX, NOTE], [BOX, moved], [BOX]))[NOTE.id]).toMatchObject({ x: 250, isDeleted: true, version: 6 })
  })

  test("keeps an element the person added, and one the person deleted, as they are", () => {
    const gone = { ...NOTE, isDeleted: true, version: 2 }
    const shown = byId(merged([BOX, NOTE], [BOX, gone, MINE], [BOX]))
    expect([shown[MINE.id], shown[NOTE.id]]).toEqual([MINE, gone])
  })

  test("takes the agent's change of an element the editor gave a later version as it opened the file, which reconcile alone would drop", () => {
    const opened = { ...BOX, version: 3, versionNonce: 11 }
    const theirs = { ...BOX, x: 40, version: 2, versionNonce: 12 }
    const synced = versionsOf([opened])
    expect(byId(merged([BOX], [opened], [theirs], synced))[BOX.id]).toBe(theirs)
    expect(byId(reconciled([opened], [theirs]))[BOX.id], "reconcile alone keeps the editor's").toBe(opened)
  })

  test("leaves to reconcile's version rule an element both changed, which keeps the person's later version", () => {
    const moved = { ...BOX, x: 90, version: 4 }
    const theirs = { ...BOX, x: 40, version: 2, versionNonce: 12 }
    expect(byId(merged([BOX], [moved], [theirs]))[BOX.id]).toBe(moved)
  })

  test("adds the elements the agent added and keeps what neither changed", () => {
    const shown = merged([BOX], [BOX], [BOX, ARROW])
    expect(shown.map(({ id }) => id)).toEqual([BOX.id, ARROW.id])
  })

  test("leaves an element the agent did not change as the editor shows it", () => {
    const opened = { ...BOX, version: 3 }
    expect(byId(merged([BOX], [opened], [BOX], versionsOf([opened])))[BOX.id]).toBe(opened)
  })
})

test("the agent's changes are the elements its file adds or holds at another version or nonce than the base, among the base's ids", () => {
  const changes = agentChanges(fileText([BOX, ARROW, { ...NOTE, isDeleted: true }]), [BOX, { ...ARROW, versionNonce: 21 }, NOTE])
  expect([[...changes.base], [...changes.changed]]).toEqual([[BOX.id, ARROW.id], [ARROW.id, NOTE.id]])
})

test("the elements a merge changed are those it added or holds at another version or nonce", () => {
  expect([...changedIds([BOX, ARROW, NOTE], [BOX, { ...ARROW, versionNonce: 21 }, { ...NOTE, version: 2 }, MINE])]).toEqual([ARROW.id, NOTE.id, MINE.id])
})

test("once merged, the editor counts each element it took from the agent at the agent's version, though the merge restored it anew", () => {
  const theirs = [{ ...BOX, version: 2 }, ARROW]
  const mine = { ...ARROW, version: 2, versionNonce: 21 }
  const synced = syncedAfter([{ ...theirs[0] }, mine, NOTE], theirs, versionsOf([{ ...BOX, version: 7 }, ARROW, NOTE]))
  expect([...synced]).toEqual([
    [BOX.id, 2],
    [ARROW.id, ARROW.version],
    [NOTE.id, NOTE.version],
  ])
})

describe("unbound", () => {
  const gone: Linked = { id: "gone", version: 1, versionNonce: 50, isDeleted: true }
  const kept: Linked = { id: "kept", version: 1, versionNonce: 60 }
  const bumped = (element: Linked, fields: Partial<Linked>): Linked => ({ ...element, ...fields, version: element.version + 1 })

  test.each<[string, Linked, Partial<Linked>]>([
    ["an arrow's bindings", { ...ARROW, startBinding: { elementId: gone.id }, endBinding: { elementId: "missing" } }, { startBinding: null, endBinding: null }],
    ["a label's container", { ...NOTE, containerId: gone.id }, { containerId: null }],
    ["a frame", { ...MINE, frameId: "missing" }, { frameId: null }],
    ["a shape's bound elements", { ...BOX, boundElements: [{ id: gone.id }, { id: kept.id }] }, { boundElements: [{ id: kept.id }] }],
  ])("%s naming a deleted or missing element let go of it, one version on", (_, element, fields) => {
    expect(unbound([gone, kept, element], bumped)).toEqual([gone, kept, { ...element, ...fields, version: element.version + 1 }])
  })

  test("an element naming only live elements, or itself deleted, stays as it was", () => {
    const arrow: Linked = { ...ARROW, startBinding: { elementId: kept.id }, boundElements: [{ id: kept.id }] }
    const deleted: Linked = { ...gone, id: "deleted arrow", startBinding: { elementId: gone.id } }
    const elements = [gone, kept, arrow, deleted]
    expect(unbound(elements, bumped)).toEqual(elements)
  })
})
