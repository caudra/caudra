import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { LimitQuestion } from "#web/spaces/refusal-card"
import { HubLibraryPage } from "#web/library/hub-page"
import { buttonNamed, changeElsewhere, click, flush, htmlWith, mount, pause, saveButton, shows, testId, testIds, unmount } from "#web/test/spaces"
import { HUB_LIBRARY_PATH, type HubKind } from "@/library/api"
import { ALL_SPACES, GENERAL, SPACE_ACCESS_PATH, SPACES_PATH, type Blockers } from "@/spaces/api"
import { ACCESS_FAILED, ALLOW, ALLOWED, allowedIn, BLOCK, BLOCKED_HERE, blockedBy, TRY_AGAIN } from "@/spaces/text"
import { CANARY, ONLY_GENERAL, OUT_OF_REACH, RELEASE, saves, spacesHub, TEST_SPACES, TWO_RELEASES, WITHOUT_CLIENT, type SpacesHub } from "@/test/spaces"

const SKILLS = { part: "skill", items: ["hub:audit", "audit"] }
const PROFILES = { part: "profile", items: ["hub:terse"] }
const BLOCKED = { "hub:audit": { [RELEASE]: RELEASE, [CANARY]: RELEASE } }
const entry = (kind: HubKind, name: string, source = "library") => ({ id: `${source}_${name}`, kind, name, revision: "1", source, all_nodes: false, holders: [] })
const LIBRARY = { revision: "3", entries: [entry("skill", "audit"), entry("skill", "audit", "own"), entry("profile", "terse"), entry("command", "run")] }

afterEach(unmount)

const library = (blocked: Blockers = BLOCKED) => spacesHub({ answers: { [HUB_LIBRARY_PATH]: LIBRARY, [SPACE_ACCESS_PATH]: { blocked } } })

async function open(hub: SpacesHub, answer?: () => Promise<Response> | undefined) {
  const requests: unknown[] = []
  const fetch = hub.fetch
  hub.fetch = async (path, init) => {
    if (path !== SPACE_ACCESS_PATH) return fetch(path, init)
    requests.push(JSON.parse(String(init?.body)))
    return answer?.() ?? fetch(path, init)
  }
  const { store } = await mount(hub, <><HubLibraryPage /><LimitQuestion /></>)
  return { requests, store }
}

const summaries = () => testIds("item-access-fold").map(({ textContent }) => textContent)
const row = (id: string) => testIds("item-access-space").find((space) => space.dataset.space === id)!
const change = (id: string) => testId("item-access-change", row(id))

test("the library reads each part once, skips commands and updates only when the spaces change", async () => {
  const hub = library()
  const { store, requests } = await open(hub)
  expect(testIds("hub-library-entry-name").map(({ textContent }) => textContent)).toEqual(["hub:audit", "audit", "hub:terse", "run"])
  expect(summaries()).toEqual([allowedIn(3, 5), allowedIn(5, 5), allowedIn(5, 5)])
  await click(testId("item-access-fold"))
  await click(testId("hub-library-select"))
  await changeElsewhere(hub, store, { ...TEST_SPACES, spaces: TEST_SPACES.spaces.map((space) => ({ ...space, spent: { ...space.spent, usd: 5 } })) })
  expect(requests).toEqual([SKILLS, PROFILES])
  expect(testIds("item-access-space").map((space) => space.dataset.space)).toEqual(TEST_SPACES.spaces.map(({ id }) => id))
  expect(row(GENERAL).textContent).toContain(ALLOWED)
  expect(row(RELEASE).textContent).toContain(BLOCKED_HERE)
  expect(row(CANARY).textContent).toContain(blockedBy("Release"))
  expect(change(CANARY) === null).toBe(true)
  await changeElsewhere(hub, store, { ...TWO_RELEASES, revision: TEST_SPACES.revision + 1 })
  expect(requests).toEqual([SKILLS, PROFILES, SKILLS, PROFILES])
  expect(row(CANARY).textContent).toContain(blockedBy("Caudra/Release"))
  expect(summaries()[0]).toBe(allowedIn(4, 6))
})

test("a baseline block names All spaces and only that row can lift it", async () => {
  const all = Object.fromEntries(TEST_SPACES.spaces.map(({ id }) => [id, ALL_SPACES]))
  await open(library({ "hub:audit": all }))
  await click(buttonNamed(allowedIn(0, 5)))
  expect(row(GENERAL).textContent).toContain(blockedBy("All spaces"))
  expect(testIds("item-access-change").length).toBe(1)
  expect(change(ALL_SPACES)?.textContent).toBe(`${ALLOW}…`)
})

test.each([
  [RELEASE, ALLOW, "allow", "skill", "hub:audit"],
  [ALL_SPACES, BLOCK, "block", "skill", "hub:audit"],
  [RELEASE, BLOCK, "block", "skill", "audit"],
  [RELEASE, BLOCK, "block", "profile", "hub:terse"],
] as const)("the change in %s previews %s before it saves: %s %s %s", async (space, action, path, part, item) => {
  const hub = library()
  hub.write = saves(space)
  await open(hub)
  const entry = testIds("hub-library-entry").find((row) => testId("hub-library-entry-name", row)?.textContent === item)!
  await click(testId("item-access-fold", entry))
  expect(change(space)?.textContent).toBe(`${action}…`)
  await click(change(space))
  const request = { method: "POST", path: `${SPACES_PATH}/${space}/${path}`, revision: `"${TEST_SPACES.revision}"`, body: { part, item } }
  expect(hub.sent).toEqual([{ ...request, preview: true }])
  expect(saveButton().textContent).toBe(action)
  await click(saveButton())
  expect(hub.sent).toEqual([{ ...request, preview: true }, { ...request, preview: false }])
})

test.each(OUT_OF_REACH)("if the space %s during review the dialog stays and explains why", async (_, view, refuse, reason) => {
  const hub = library()
  const { store } = await open(hub)
  await click(testId("item-access-fold"))
  await click(change(RELEASE))
  hub.write = refuse
  await changeElsewhere(hub, store, view)
  await pause()
  expect(testId("space-allow")?.textContent).toContain(reason)
  expect(saveButton().disabled).toBe(true)
})

test("a machine managed elsewhere shows access without offering changes", async () => {
  const hub = library()
  hub.view = { ...TEST_SPACES, managed_by: "Home hub" }
  await open(hub)
  await click(testId("item-access-fold"))
  expect(row(RELEASE).textContent).toContain(BLOCKED_HERE)
  expect(shows("item-access-change")).toBe(false)
})

test("a failed read says so once for the page and retries only the lists still missing", async () => {
  const hub = library()
  let failures = 3
  const { requests } = await open(hub, () => failures-- > 0 ? Promise.resolve(new Response(null, { status: 500 })) : undefined)
  expect([...document.querySelectorAll('[role="alert"]')].map(({ textContent }) => textContent)).toEqual([ACCESS_FAILED])
  expect(summaries()).toEqual([])
  await click(buttonNamed(TRY_AGAIN))
  expect(summaries()).toEqual([allowedIn(5, 5)])
  await click(buttonNamed(TRY_AGAIN))
  expect(requests).toEqual([SKILLS, PROFILES, SKILLS, PROFILES, SKILLS])
  expect(summaries()[0]).toBe(allowedIn(3, 5))
  expect(document.body.textContent).not.toContain(ACCESS_FAILED)
})

test("an answer from before a space disappeared cannot replace the new one", async () => {
  const hub = library()
  const late = Promise.withResolvers<Response>()
  const { store } = await open(hub, () => hub.view === TEST_SPACES ? late.promise : undefined)
  expect(summaries()).toEqual([])
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  await act(async () => late.resolve(Response.json({ blocked: {} })))
  await flush()
  expect(summaries()[0]).toBe(allowedIn(2, 4))
})

test("while the spaces update the opener keeps focus but cannot act on an old answer", async () => {
  const hub = library()
  const late = Promise.withResolvers<Response>()
  const { store } = await open(hub, () => hub.view === WITHOUT_CLIENT ? late.promise : undefined)
  await click(testId("item-access-fold"))
  const button = change(RELEASE)!
  button.focus()
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect(document.activeElement === button).toBe(true)
  await click(button)
  expect(hub.sent).toEqual([])
  await act(async () => late.resolve(Response.json({ blocked: {} })))
  await flush()
  expect(document.activeElement === button).toBe(true)
  expect(button.textContent).toBe(`${BLOCK}…`)
})

test("a hub with only General shows no access lines and asks for none", async () => {
  const hub = library()
  hub.view = ONLY_GENERAL
  const { requests, store } = await open(hub)
  expect(shows("item-access")).toBe(false)
  expect(await htmlWith(store, null)).toBe(await htmlWith(store, ONLY_GENERAL))
  expect(requests).toEqual([])
})
