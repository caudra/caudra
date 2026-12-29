import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { changeDiffSchema, type ChangeView, type EditRequest } from "@/acp/changes"
import TurnFiles from "#web/changes/turn-files"
import { SIDE_BY_SIDE } from "#web/chat/change-diff"
import { LiveOutput } from "#web/chat/tools/bodies/kit"
import { OutputBody } from "#web/chat/tools/bodies/output"
import "#web/diff/view"
import { ServicesContext } from "@/chat/transcript"
import { createAppStore, StoreContext, type AppState } from "@/store"

const SESSION = "session"
const PATH = "src/lib.rs"
const PATCH = "@@ -40,2 +40,2 @@\n keep\n-old\n+new\n"
/** What the server makes of `PATCH`: its two sides, numbered from line 40 of the file. */
const PATCH_VIEW: ChangeView = {
  before: "keep\nold\n",
  after: "keep\nnew\n",
  structure: {
    version: 1, engine: "line:no_grammar", stat: { added: 1, removed: 1 }, old_hash: "", new_hash: "", moves: [],
    hunks: [{ before_start: 1, after_start: 1, kind: "Edited", folds: [], rows: [["=", 1, 1], ["-", 2, []], ["+", 2, []]] }],
  },
  excerpt: { old: [[1, 40]], new: [[1, 40]] },
}
const SETTLE_TURNS = 10
const TURN_DIFF = changeDiffSchema.parse(
  JSON.parse(readFileSync(new URL("./fixtures/acp/session-changes-diff.json", import.meta.url), "utf8"))
)

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function storeWith(state: Partial<AppState>) {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  store.setState(state)
  return store
}

type EditDiff = (request: EditRequest) => Promise<ChangeView | null>

async function mount(node: ReactNode, editDiff?: EditDiff, store = storeWith({})) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<StoreContext value={store}><ServicesContext value={{ editDiff }}>{node}</ServicesContext></StoreContext>))
  await settle()
  return container
}

/** Lets requests answer and lazy modules load. */
async function settle() {
  for (let turn = 0; turn < SETTLE_TURNS; turn++) await act(async () => { await Bun.sleep(1) })
}

/** A card of `patch`, which this page has not asked the server about yet unless a test before did. */
const patchCard = (patch: string) => <OutputBody output={{ Patch: { files: [{ path: PATH, patch, additions: 1, deletions: 1, truncated: false }] } }} scope="patch" />
const gutter = (container: HTMLElement) => [...container.querySelectorAll<HTMLElement>(".cm-lineNumbers .cm-gutterElement")].filter(element => element.style.visibility !== "hidden" && element.textContent !== "").map(element => element.textContent)

test("a patch card draws the server's view, numbered from where its hunk sits in the file", async () => {
  const editDiff = mock(async (_request: EditRequest): Promise<ChangeView | null> => PATCH_VIEW)
  const container = await mount(patchCard(PATCH), editDiff)

  expect(editDiff).toHaveBeenCalledWith({ patch: PATCH })
  expect(container.querySelector('[data-testid="change-diff"]')).not.toBeNull()
  expect(gutter(container)).toContain("41")
  expect(container.querySelector("[data-old-line]")?.getAttribute("data-old-line")).toBe("41")
})

test("a patch card names its file once and numbers no line after the final line break", async () => {
  const { excerpt: _, ...whole } = PATCH_VIEW
  const container = await mount(patchCard(`${PATCH} whole\n`), async () => whole)

  expect(container.querySelector('[data-testid="change-diff"]')).not.toBeNull()
  expect(container.textContent?.split(PATH)).toHaveLength(2)
  expect(gutter(container)).toEqual(["1", "2"])
})

test("a diff opens unified, and its side by side toggle splits it", async () => {
  const container = await mount(patchCard(`${PATCH} split\n`), async () => PATCH_VIEW)
  const toggle = container.querySelector<HTMLButtonElement>(`button[aria-label="${SIDE_BY_SIDE}"]`)!
  const layout = () => container.querySelector("[data-layout]")?.getAttribute("data-layout")

  expect(toggle.getAttribute("aria-pressed")).toBe("false")
  expect(layout()).toBe("unified")
  await act(async () => toggle.click())
  await settle()

  expect(toggle.getAttribute("aria-pressed")).toBe("true")
  expect(layout()).toBe("split")
})

test.each<[string, ReactNode, ChangeView | null, number]>([
  ["a patch still being written is not sent", <LiveOutput value>{patchCard(`${PATCH}+live\n`)}</LiveOutput>, PATCH_VIEW, 0],
  ["a server that cannot diff it leaves the patch as text", patchCard(`${PATCH}+refused\n`), null, 1],
])("%s", async (_name, node, answer, asked) => {
  const editDiff = mock(async (): Promise<ChangeView | null> => answer)
  const container = await mount(node, editDiff)

  expect(editDiff).toHaveBeenCalledTimes(asked)
  expect(container.querySelector('[data-testid="change-diff"]')).toBeNull()
  expect(container.textContent).toContain("+new")
})

test("a turn's file shows each edit the server drew, and says which it left out", async () => {
  const changeDiff = mock(async () => ({ ...TURN_DIFF, edits: [...TURN_DIFF.edits, { type: "tooLarge" as const }] }))
  const container = await mount(
    <TurnFiles sessionId={SESSION} turn={{ messageId: "turn", files: [{ path: PATH, kind: "modified", additions: 1, deletions: 1 }], omittedFiles: 0, mayMissEdits: false }} />,
    undefined,
    storeWith({ changeDiff })
  )
  await act(async () => (container.querySelector<HTMLButtonElement>('button[aria-expanded="false"]')!).click())
  await settle()

  expect(changeDiff).toHaveBeenCalledWith(SESSION, "turn", PATH)
  expect(container.querySelectorAll('[data-testid="change-diff"]')).toHaveLength(TURN_DIFF.edits.length)
  expect(container.textContent).toContain("This edit is too large to show here.")
})
