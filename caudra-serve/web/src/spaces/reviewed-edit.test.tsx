import { afterEach, expect, test } from "bun:test"
import { act, useState } from "react"

import { PREVIEW_DELAY_MS, problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { buttonNamed, changeElsewhere, click, flush, mount, pause, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { SPACES_PATH, type Limits, type Written } from "@/spaces/api"
import { partOf, spaceOf, withPart } from "@/spaces/model"
import { affectedText, andMore, NOTHING_USED, quietText, SAVE, SPACE_CHANGED, SPACE_GONE, TRY_AGAIN } from "@/spaces/text"
import { INFO_PATH, SIGNED_OUT, UNAUTHORIZED, useApp } from "@/store"
import { refused, RELEASE, spacesHub, TEST_SPACES, withSpace, written, type SpacesHub } from "@/test/spaces"

const NOT_FOUND = 404
const CONFLICT = 409
const PRECONDITION_FAILED = 412
const UNPROCESSABLE = 422
const SERVER_ERROR = 500
const UNKNOWN_SPACE = `No space ${RELEASE}.`
const BAD_NAME = "The entry has an empty name."
const NOT_NOW = "The spaces are being written by another process."
const DISK_FULL = "The disk is full."
const STOPPED = { session: "s1", name: "Fix the build", space: RELEASE, stops: false, loses: ["the tool shell"] }

afterEach(unmount)

const draft = (text: string) => type(testId("draft"), text)
const drafted = () => (testId("draft") as HTMLInputElement).value
const stale = () => refused(PRECONDITION_FAILED, { error: SPACE_CHANGED, kind: "stale_revision" })
const signedOut = () => refused(UNAUTHORIZED, { error: "Sign in first.", kind: "signed_out" })
/** What the dialog says of a refusal and of a change elsewhere. */
const told = () => [...testIds("space-changed"), ...testIds("space-edit-failed")].map(({ textContent }) => textContent)

/** Blocks one more tool in Release, as the dialog of a limit does. */
function BlockTool({ onSaved }: { onSaved: (written: Written) => void }) {
  const limits = useApp((state) => spaceOf(state.spaces!, RELEASE)!.limits)
  const [tool, setTool] = useState("")
  const review = useReviewedEdit(
    tool === "" ? null : { kind: "change", id: RELEASE, patch: { limits: withPart(limits, "tools", { except: [tool] }) } },
    onSaved,
    () => undefined,
    partOf(limits, "tools"),
  )
  return (
    <ReviewedDialog title="Tools in Release" action={SAVE} review={review} quiet={quietText("tools")} fields={["limits.tools"]} close={() => undefined} testId="space-limit">
      <input value={tool} onChange={(event) => setTool(event.target.value)} data-testid="draft" />
      <p data-testid="problem">{problemAt(review, "limits.tools")}</p>
    </ReviewedDialog>
  )
}

/** Opens the dialog on `hub`, and keeps what it saved. */
async function open(hub: SpacesHub) {
  const saved: Written[] = []
  const { store } = await mount(hub, <BlockTool onSaved={(answer) => void saved.push(answer)} />)
  return { store, saved }
}

test("Save waits for the preview of this very draft", async () => {
  const answers: ((written: Written) => void)[] = []
  const hub = spacesHub({ write: ({ preview }) => (preview ? new Promise((resolve) => void answers.push(resolve)) : written({ revision: 13, change: 40 })) })
  const { saved } = await open(hub)
  await pause()
  expect([hub.sent.length, saveButton().disabled]).toEqual([0, true])

  await draft("shell")
  await pause(PREVIEW_DELAY_MS - 1)
  expect(hub.sent).toEqual([])
  await pause(1)
  expect(hub.sent.map(({ preview, body }) => [preview, body])).toEqual([[true, { limits: { tools: { except: ["shell"] } } }]])
  expect(saveButton().disabled).toBe(true)

  await draft("browser")
  await act(async () => answers[0]!(written({ affected: [STOPPED] })))
  await flush()
  expect(saveButton().disabled).toBe(true)

  await pause()
  await act(async () => answers[1]!(written()))
  await flush()
  expect(saveButton().disabled).toBe(false)
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, revision: '"12"', body: { limits: { tools: { except: ["browser"] } } } })
  expect(saved).toEqual([written({ revision: 13, change: 40 })])
})

test("a save at an old revision keeps the draft, says so, and goes through at the new one", async () => {
  const hub = spacesHub()
  const { saved } = await open(hub)
  await draft("browser")
  await pause()
  hub.write = ({ revision }) => (revision === '"12"' ? stale() : written({ revision: 13, change: 41 }))
  hub.view = withSpace(TEST_SPACES, RELEASE, { limits: { tools: { except: ["shell"] }, effort: "low" } })
  await click(saveButton())
  expect([told(), drafted(), saveButton().disabled, saved]).toEqual([[SPACE_CHANGED], "browser", true, []])

  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, revision: '"13"', body: { limits: { tools: { except: ["browser"] }, effort: "low" } } })
  expect(saved).toHaveLength(1)
})

test("a save that the server refuses says why and keeps the draft", async () => {
  const hub = spacesHub()
  const { saved } = await open(hub)
  await draft("browser")
  await pause()
  hub.write = () => refused(CONFLICT, { error: NOT_NOW, kind: "managed" })
  await click(saveButton())
  expect([told(), drafted(), saved]).toEqual([[NOT_NOW], "browser", []])
})

test("spaces that cannot be read again after that say it once, and are read when asked", async () => {
  const hub = spacesHub()
  await open(hub)
  await draft("browser")
  await pause()
  hub.write = ({ revision }) => (revision === '"12"' ? stale() : written({ revision: 13 }))
  hub.view = withSpace(TEST_SPACES, RELEASE, { paused: true })
  hub.down = [SPACES_PATH]
  await click(saveButton())
  expect(told()).toEqual([SPACE_CHANGED])

  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  await pause()
  await pause()
  expect([told(), saveButton().disabled]).toEqual([[SPACE_CHANGED], false])
})

test("a draft that is being saved is not previewed again, as it would clash with itself, nor told as a change elsewhere", async () => {
  const save = Promise.withResolvers<Written>()
  const hub = spacesHub({ write: ({ preview }) => (preview ? written() : save.promise) })
  const { store, saved } = await open(hub)
  await draft("browser")
  await pause()
  await click(saveButton())
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { limits: { tools: { except: ["browser"] } } }))
  await pause()
  expect([hub.sent.map(({ preview }) => preview), told()]).toEqual([[true, false], []])
  await act(async () => save.resolve(written({ revision: 13, change: 40 })))
  await flush()
  expect(saved).toHaveLength(1)
})

test.each<[string, Limits, boolean]>([
  ["another part", { tools: { except: ["shell"] }, budget: { usd: 5, per: "day" } }, false],
  ["this part", { tools: { except: ["shell", "file_write"] } }, true],
])("a change of %s elsewhere makes the edit anew", async (_, limits, told) => {
  const hub = spacesHub()
  const { store } = await open(hub)
  await draft("browser")
  await pause()
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { limits }))
  expect(shows("space-changed")).toBe(told)
  expect(saveButton().disabled).toBe(true)
  await pause()
  expect(saveButton().disabled).toBe(false)
  expect(hub.sent.at(-1)).toMatchObject({ preview: true, revision: '"13"', body: { limits: { ...limits, tools: { except: ["browser"] } } } })
})

test("who a change affects shows below the editor, or that it affects nobody", async () => {
  const affected = Array.from({ length: 14 }, (_, index) => ({ ...STOPPED, session: `s${index}` }))
  const hub = spacesHub({ write: () => written({ affected, warnings: ["No tool is named shel."] }) })
  await open(hub)
  await draft("shell")
  await pause()
  const lines = [...document.querySelectorAll('[data-testid="space-review-affected"] li')].map((line) => line.textContent)
  expect(lines).toEqual([...Array.from({ length: 10 }, () => affectedText(STOPPED, "Caudra/Release")), andMore(4)])
  expect(testId("space-review-warnings")?.textContent).toBe("No tool is named shel.")

  hub.write = () => written()
  await draft("browser")
  await pause()
  expect(testId("space-review")?.textContent).toContain(NOTHING_USED)
  expect(shows("space-review-affected")).toBe(false)
})

test("a value the server does not take is told at its field, and nothing can be saved", async () => {
  await open(spacesHub({ write: () => refused(UNPROCESSABLE, { error: BAD_NAME, kind: "invalid", field: "limits.tools" }) }))
  await draft(" ")
  await pause()
  expect(testId("problem")?.textContent).toBe(BAD_NAME)
  expect([shows("space-edit-failed"), saveButton().disabled]).toEqual([false, true])
})

test("a space that is gone is said, and the spaces are read again without it", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: () => refused(NOT_FOUND, { error: UNKNOWN_SPACE, kind: "unknown_space" }) })
  await open(hub)
  const before = hub.read.length
  await draft("shell")
  await pause()
  expect(said()).toEqual([[SPACE_GONE, false]])
  expect(hub.read.length).toBe(before + 1)
})

test.each<[string, () => Promise<Response>, string]>([
  ["no server answered", () => Promise.reject(new Error(DISK_FULL)), DISK_FULL],
  ["the server failed", async () => refused(SERVER_ERROR, { error: DISK_FULL, kind: "unreadable" }), DISK_FULL],
  ["another window signed this browser in again", async () => signedOut(), SIGNED_OUT],
])("a preview can be asked for again when %s", async (_, write, why) => {
  const hub = spacesHub({ write })
  const { fetch } = hub
  hub.fetch = async (path, init) => (path === INFO_PATH ? Response.json({}) : fetch(path, init))
  await open(hub)
  await draft("shell")
  await pause()
  expect(told()).toEqual([why])
  hub.write = () => written()
  await click(buttonNamed(TRY_AGAIN))
  await pause()
  expect([told(), saveButton().disabled]).toEqual([[], false])
})

test("a browser that was signed out shows no reason, as the sign-in page says it", async () => {
  await open(spacesHub({ write: signedOut }))
  await draft("shell")
  await pause()
  expect([told(), saveButton().disabled]).toEqual([[], true])
})
