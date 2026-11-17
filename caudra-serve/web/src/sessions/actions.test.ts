import { expect, mock, test } from "bun:test"

import { Refused } from "@/lib/api"
import { createUndoHistory, undoHistory } from "@/lib/undo"
import { RENAME_CLOSED, renameSession, RENAME_FEATURE, sessionFeatures } from "@/sessions/rename"
import { createAppStore } from "@/store"
import type { ListedSession } from "@/sessions/api"
import type { SessionChange } from "@/sessions/meta"
import { pinOrder } from "@/sessions/organization"

const PARAMS = { sessionId: "one", title: "New title" }
const REFUSED = "The session is open"
const ROW = {
  id: "one",
  cwd: "/work",
  title: "Old title",
  name: "Prompt",
  pinned: true,
  pinOrder: 7,
  archivedAt: null,
}

test.each([
  [true, true],
  [true, false],
  [false, true],
  [false, false],
])("409 rename respects host and capability (%s, %s)", async (openHere, supported) => {
  const patch = mock(async () => {
    throw new Refused(REFUSED, 409)
  })
  const rename = mock(async () => ({ title: PARAMS.title }))
  const request = renameSession(PARAMS, patch, openHere!, () => supported!, rename)
  if (openHere && supported) expect(await request).toBe(PARAMS.title)
  else await expect(request).rejects.toThrow(RENAME_CLOSED)
  expect(rename.mock.calls.length).toBe(openHere && supported ? 1 : 0)
})

test("closed-session rename uses REST and does not conceal other errors", async () => {
  const rename = mock(async () => ({ title: "wrong" }))
  expect(
    await renameSession(
      PARAMS,
      async () => ({ ...ROW, title: PARAMS.title }),
      false,
      () => true,
      rename
    )
  ).toBe(PARAMS.title)
  await expect(
    renameSession(
      PARAMS,
      async () => {
        throw new Refused("Not found", 404)
      },
      true,
      () => true,
      rename
    )
  ).rejects.toThrow("Not found")
  expect(rename).not.toHaveBeenCalled()
  expect(sessionFeatures({ caudra: { features: [RENAME_FEATURE] } })).toEqual([RENAME_FEATURE])
  expect(sessionFeatures({ caudra: { features: [false] } })).toEqual([])
})

test("Undo runs once from toast or shortcut, keeps failures retryable and reverses newest first", async () => {
  const history = createUndoHistory()
  const calls: string[] = []
  const first = history.add(() => {
    calls.push("first")
  })
  const second = history.add(() => {
    calls.push("second")
  })
  await history.undo()
  await second()
  await first()
  await history.undo()
  expect(calls).toEqual(["second", "first"])
  let refused = true
  history.add(() => {
    if (refused) throw new Error(REFUSED)
    calls.push("retry")
  })
  await expect(history.undo()).rejects.toThrow(REFUSED)
  refused = false
  await history.undo()
  expect(calls.at(-1)).toBe("retry")
})

test("archive disappears only after success and Undo restores persisted placement", async () => {
  const changes: SessionChange[] = []
  const store = createAppStore({
    fetch: (async (_url, init) => {
      const change = JSON.parse(init?.body as string) as SessionChange
      changes.push(change)
      return Response.json({
        id: ROW.id,
        pinned: ROW.pinned,
        pinOrder: ROW.pinOrder,
        archivedAt: change.archived ? 123 : null,
      })
    }) as typeof fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  store.setState({ listed: [ROW], archived: [] })
  await store.getState().changeSession(ROW, { archived: true }, "Session archived")
  expect(store.getState().listed).toEqual([])
  expect(store.getState().archived?.[0]?.archivedAt).toBe(123)
  await undoHistory.undo()
  expect(store.getState().listed).toEqual([ROW])
  expect(store.getState().archived).toEqual([])
  expect(changes).toEqual([{ archived: true }, { archived: false }])
})

test("delete drops each deleted row everywhere and stops at the first refusal", async () => {
  const store = createAppStore({
    fetch: (() => new Promise(() => undefined)) as unknown as typeof fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  const archived = { ...ROW, id: "two", archivedAt: 5 }
  const refused = { ...ROW, id: "three" }
  const kept = { ...ROW, id: "four" }
  const deleteSession = mock(async (row: ListedSession) => {
    if (row.id === refused.id) throw new Error(REFUSED)
  })
  const forgetCardLink = mock((_session: string) => undefined)
  store.setState({
    listed: [ROW, refused, kept],
    archived: [archived],
    known: { [ROW.id]: ROW, [archived.id]: archived, [refused.id]: refused },
    deleteSession,
    forgetCardLink,
  })

  await expect(store.getState().deleteSessions([ROW, archived, refused, kept])).rejects.toThrow(REFUSED)

  expect(deleteSession.mock.calls.map(([row]) => row.id)).toEqual([ROW.id, archived.id, refused.id])
  expect(forgetCardLink.mock.calls.map(([session]) => session)).toEqual([ROW.id, archived.id])
  expect(store.getState().listed).toEqual([refused, kept])
  expect(store.getState().archived).toEqual([])
  expect(Object.keys(store.getState().known)).toEqual([refused.id])
})

test.each([true, false])(
  "pin reorder and Undo preserve order with numbered or unnumbered pins (%s)",
  async (numbered) => {
    const rows = [
      ROW,
      { ...ROW, id: "two", pinOrder: numbered ? 9 : null },
      { ...ROW, id: "three", pinOrder: numbered ? 10 : null },
    ]
    const store = createAppStore({
      fetch: (async (url, init) => {
        const id = String(url).split("/").at(-1)!
        const change = JSON.parse(init?.body as string)
        return Response.json({ id, pinned: true, pinOrder: change.pinOrder, archivedAt: null })
      }) as typeof fetch,
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: queueMicrotask,
      newPromptId: () => "prompt",
      setTimeout: () => () => undefined,
    })
    store.setState({ listed: rows })
    const order = () => [...store.getState().listed!].sort(pinOrder).map((row) => row.id)
    await store.getState().reorderPin("three", "one")
    expect(order()).toEqual(["three", "one", "two"])
    await undoHistory.undo()
    expect(order()).toEqual(["one", "two", "three"])
  }
)
