import { afterEach, expect, jest, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toast } from "sonner"

import { PREVIEW_DELAY_MS, problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { toastsFromNow } from "#web/test/toasts"
import type { Limits, Written } from "@/spaces/api"
import { partOf, spaceOf, withPart } from "@/spaces/model"
import { affectedText, andMore, NOTHING_USED, quietText, SAVE, SPACE_CHANGED, TRY_AGAIN } from "@/spaces/text"
import { createAppStore, StoreContext, useApp, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import { refused, RELEASE, spacesHub, TEST_SPACES, withSpace, written, type SpacesHub } from "@/test/spaces"

const PRECONDITION_FAILED = 412
const NOT_FOUND = 404
const UNPROCESSABLE = 422
const GONE_TEXT = "This space no longer exists."
const BAD_NAME = "The entry has an empty name."
const STOPPED = { session: "s1", name: "Fix the build", space: RELEASE, stops: false, loses: ["the tool shell"] }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  toast.dismiss()
})

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const flush = async () => { for (let round = 0; round < 20; round++) await act(async () => undefined) }
/** Lets the pause after the last change of the draft run out. */
const pause = async (ms = PREVIEW_DELAY_MS) => {
  await act(async () => void jest.advanceTimersByTime(ms))
  await flush()
}
const saveButton = () => testId("space-edit-save") as HTMLButtonElement

async function type(text: string) {
  const input = testId("draft") as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await flush()
}

async function save() {
  await act(async () => saveButton().click())
  await flush()
}

/** Blocks one more tool in Release, as the dialog of a limit does. */
function BlockTool({ onSaved }: { onSaved: (written: Written) => void }) {
  const limits = useApp((state) => spaceOf(state.spaces!, RELEASE)!.limits)
  const [tool, setTool] = useState("")
  const review = useReviewedEdit(
    tool === "" ? null : { kind: "change", id: RELEASE, patch: { limits: withPart(limits, "tools", { except: [tool] }) } },
    onSaved,
    partOf(limits, "tools"),
  )
  return (
    <ReviewedDialog title="Tools in Release" action={SAVE} review={review} quiet={quietText("tools")} fields={["limits.tools"]} close={() => undefined} testId="space-limit">
      <input value={tool} onChange={(event) => setTool(event.target.value)} data-testid="draft" />
      <p data-testid="problem">{problemAt(review, "limits.tools")}</p>
    </ReviewedDialog>
  )
}

async function mount(hub: SpacesHub): Promise<{ store: AppStore; saved: Written[] }> {
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: hub.fetch,
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (run) => queueMicrotask(run),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  await store.getState().refreshSpaces()
  jest.useFakeTimers()
  const saved: Written[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><BlockTool onSaved={(answer) => void saved.push(answer)} /></StoreContext.Provider>))
  await flush()
  return { store, saved }
}

test("Save waits for the preview of this very draft", async () => {
  const answers: ((written: Written) => void)[] = []
  const hub = spacesHub({ write: ({ preview }) => (preview ? new Promise((resolve) => void answers.push(resolve)) : written({ revision: 13, change: 40 })) })
  const { saved } = await mount(hub)
  await pause()
  expect([hub.sent.length, saveButton().disabled]).toEqual([0, true])

  await type("shell")
  await pause(PREVIEW_DELAY_MS - 1)
  expect(hub.sent).toEqual([])
  await pause(1)
  expect(hub.sent.map(({ preview, body }) => [preview, body])).toEqual([[true, { limits: { tools: { except: ["shell"] } } }]])
  expect(saveButton().disabled).toBe(true)

  await type("browser")
  await act(async () => answers[0]!(written({ affected: [STOPPED] })))
  await flush()
  expect(saveButton().disabled).toBe(true)

  await pause()
  await act(async () => answers[1]!(written()))
  await flush()
  expect(saveButton().disabled).toBe(false)
  await save()
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, revision: '"12"', body: { limits: { tools: { except: ["browser"] } } } })
  expect(saved).toEqual([written({ revision: 13, change: 40 })])
})

test("a save at an old revision keeps the draft, says so, and goes through at the new one", async () => {
  const hub = spacesHub()
  const { saved } = await mount(hub)
  await type("browser")
  await pause()
  hub.write = ({ revision }) => (revision === '"12"' ? refused(PRECONDITION_FAILED, { error: SPACE_CHANGED, kind: "stale_revision" }) : written({ revision: 13, change: 41 }))
  hub.view = withSpace(TEST_SPACES, RELEASE, { limits: { tools: { only: ["file_read"] }, effort: "low" } })
  await save()
  expect(testId("space-changed")?.textContent).toBe(SPACE_CHANGED)
  expect((testId("draft") as HTMLInputElement).value).toBe("browser")
  expect([saved.length, saveButton().disabled]).toEqual([0, true])

  await pause()
  await save()
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, revision: '"13"', body: { limits: { tools: { except: ["browser"] }, effort: "low" } } })
  expect(saved).toHaveLength(1)
})

test.each<[string, Limits, boolean]>([
  ["another part", { tools: { except: ["shell"] }, budget: { usd: 5, per: "day" } }, false],
  ["this part", { tools: { except: ["shell", "file_write"] } }, true],
])("a change of %s elsewhere makes the edit anew", async (_, limits, told) => {
  const hub = spacesHub()
  const { store } = await mount(hub)
  await type("browser")
  await pause()
  hub.view = withSpace(TEST_SPACES, RELEASE, { limits })
  await act(async () => store.getState().refreshSpaces())
  expect(testId("space-changed") !== null).toBe(told)
  expect(saveButton().disabled).toBe(true)
  await pause()
  expect(saveButton().disabled).toBe(false)
  expect(hub.sent.at(-1)).toMatchObject({ preview: true, revision: '"13"', body: { limits: { ...limits, tools: { except: ["browser"] } } } })
})

test("who a change affects shows below the editor, or that it affects nobody", async () => {
  const affected = Array.from({ length: 14 }, (_, index) => ({ ...STOPPED, session: `s${index}` }))
  const hub = spacesHub({ write: () => written({ affected, warnings: ["No tool is named shel."] }) })
  await mount(hub)
  await type("shell")
  await pause()
  const lines = [...document.querySelectorAll('[data-testid="space-review-affected"] li')].map((line) => line.textContent)
  expect(lines).toEqual([...Array.from({ length: 10 }, () => affectedText(STOPPED, "Caudra/Release")), andMore(4)])
  expect(testId("space-review-warnings")?.textContent).toBe("No tool is named shel.")

  hub.write = () => written()
  await type("browser")
  await pause()
  expect(testId("space-review")?.textContent).toContain(NOTHING_USED)
  expect(testId("space-review-affected")).toBeNull()
})

test("a value the server does not take is told at its field, and nothing can be saved", async () => {
  await mount(spacesHub({ write: () => refused(UNPROCESSABLE, { error: BAD_NAME, kind: "invalid", field: "limits.tools" }) }))
  await type(" ")
  await pause()
  expect(testId("problem")?.textContent).toBe(BAD_NAME)
  expect([testId("space-edit-failed"), saveButton().disabled]).toEqual([null, true])
})

test("a space that is gone is said, and the spaces are read again without it", async () => {
  const shown = toastsFromNow()
  const hub = spacesHub({ write: () => refused(NOT_FOUND, { error: GONE_TEXT, kind: "unknown_space" }) })
  await mount(hub)
  const before = hub.read.length
  await type("shell")
  await pause()
  expect(shown().map((entry) => "title" in entry && entry.title)).toEqual([GONE_TEXT])
  expect(hub.read.length).toBe(before + 1)
})

test("a preview that no server answered can be asked for again", async () => {
  let down = true
  const hub = spacesHub({ write: () => (down ? Promise.reject(new Error("Network error")) : written()) })
  await mount(hub)
  await type("shell")
  await pause()
  const failed = testId("space-edit-failed")!
  expect(failed.textContent).toBe("Network error")
  down = false
  const again = [...document.querySelectorAll("button")].find((button) => button.textContent === TRY_AGAIN)!
  await act(async () => again.click())
  await pause()
  expect([testId("space-edit-failed"), saveButton().disabled]).toEqual([null, false])
})
