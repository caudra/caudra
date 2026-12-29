import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { addressOf, changeElsewhere, click, enter, openPage, pause, saveButton, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import type { Limits } from "@/spaces/api"
import type { Commands } from "@/spaces/model"
import { ALL_COMMANDS, ALL_COMMANDS_DETAIL, READ_ONLY_GETS_AROUND, removesPattern, SAME_AS_ABOVE, stillNoCommands } from "@/spaces/text"
import { CANARY, CLIENT, refused, saves, spacesHub, TEST_SPACES, UNPROCESSABLE, withSpace, type SpacesHub } from "@/test/spaces"

const PUSH = { tool: "shell", scope: "git push *" }
const REASON = "The pattern git push * is not valid."

const choice = (runs: Commands["runs"]) => testId(`commands-${runs}`) as HTMLInputElement
const labelOf = (runs: Commands["runs"]) => choice(runs).closest("label")!.textContent
const saved = (hub: SpacesHub) => hub.sent.filter(({ preview }) => !preview).map(({ body }) => body)

afterEach(unmount)

/** Opens the commands of the space Client, whose own limits are `limits`. */
async function open(limits: Limits, start: Partial<SpacesHub> = {}) {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits }), write: saves(CLIENT), ...start })
  await openPage(hub, addressOf("limits", CLIENT, { edit: "commands" }))
  return hub
}

async function choose(runs: Commands["runs"]) {
  await click(choice(runs))
  await pause()
}

test.each<[Limits, Commands["runs"]]>([
  [{ blocked: [PUSH] }, "all"],
  [{ read_only_commands: true }, "read_only"],
  [{ tools: { except: ["shell"] } }, "none"],
])("with the limits %j the dialog opens on the choice %s", async (limits, runs) => {
  await open(limits)
  expect([choice(runs).checked, document.activeElement === choice(runs)]).toEqual([true, true])
})

test("an Enter that is still held down on a choice saves nothing", async () => {
  const hub = await open({})
  await choose("read_only")
  act(() => choice("read_only").focus())
  await enter()
  expect([saveButton().disabled, saved(hub)]).toEqual([false, []])
})

test.each<[Commands["runs"], string | undefined, Limits]>([
  ["read_only", "Also blocked: git push *.", { read_only_commands: true }],
  ["none", undefined, { tools: { except: ["shell"] } }],
])("the choice %s keeps the commands that are blocked one by one, and says %p", async (runs, said, limits) => {
  const hub = await open({ effort: "low", blocked: [PUSH] })
  await choose(runs)
  expect(testId("commands-also-blocked")?.textContent).toBe(said)
  await click(saveButton())
  expect(saved(hub)).toEqual([{ limits: { effort: "low", blocked: [PUSH], ...limits } }])
})

test("a command that is blocked elsewhere meanwhile is shown and stays blocked", async () => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: {} }), write: saves(CLIENT) })
  const { store } = await openPage(hub, addressOf("limits", CLIENT, { edit: "commands" }))
  await choose("read_only")
  await changeElsewhere(hub, store, withSpace(hub.view, CLIENT, { limits: { blocked: [PUSH] } }))
  await pause()
  expect([testId("commands-also-blocked")?.textContent, shows("space-changed")]).toEqual(["Also blocked: git push *.", true])
  await choose("all")
  expect(testIds("blocked-pattern").map(({ textContent }) => textContent)).toEqual([PUSH.scope])
  await choose("read_only")
  await click(saveButton())
  expect(saved(hub)).toEqual([{ limits: { read_only_commands: true, blocked: [PUSH] } }])
})

test.each<[Limits["tools"], Commands["runs"], string | undefined]>([
  [{ except: ["browser", "s*"] }, "read_only", removesPattern("s*", false)],
  [{ except: ["browser", "s*"] }, "all", removesPattern("s*", false)],
  [{ only: ["file_read", "s*"] }, "none", removesPattern("s*", true)],
  [{ except: ["browser", "shell"] }, "read_only", undefined],
  [{ except: ["*"] }, "read_only", undefined],
])("with the tools %j the choice %s says that it takes a pattern away: %p", async (tools, runs, said) => {
  await open({ tools })
  expect(shows("commands-lost")).toBe(false)
  await choose(runs)
  expect(testId("commands-lost")?.textContent).toBe(said)
})

test("a command that is typed and not added keeps Save off until another choice takes its field away", async () => {
  const hub = await open({ read_only_commands: true })
  await choose("all")
  const off = [saveButton().disabled]
  await type(testId("blocked-command"), "git push")
  await pause()
  off.push(saveButton().disabled)
  await choose("none")
  expect([...off, saveButton().disabled]).toEqual([false, true, false])
  await click(saveButton())
  expect(saved(hub)).toEqual([{ limits: { tools: { except: ["shell"] } } }])
})

test("a space inside one without commands can take over that, and read-only commands do not run in it either", async () => {
  await openPage(spacesHub(), addressOf("limits", CANARY, { edit: "commands" }))
  expect(labelOf("all")).toBe(`${SAME_AS_ABOVE}Release: No commands`)
  await choose("read_only")
  expect([testId("commands-still-none")?.textContent, shows("commands-warning")]).toEqual([stillNoCommands("Release"), false])
})

test.each([
  [true, READ_ONLY_GETS_AROUND],
  [false, undefined],
])("where agents can change files: %p, read-only commands warn %p", async (writes, warning) => {
  await open({}, { view: withSpace(TEST_SPACES, CLIENT, { writes }) })
  const spoken = testId("commands-editor")!.querySelector('[role="status"]')
  expect([labelOf("all"), spoken?.textContent]).toEqual([ALL_COMMANDS + ALL_COMMANDS_DETAIL, ""])
  await choose("read_only")
  expect([testId("commands-warning")?.textContent, spoken?.textContent]).toEqual([warning, warning ?? ""])
})

test.each(["all", "none"] as const)("what the server says of a blocked command stands in the editor with the choice %s", async (runs) => {
  await open({ read_only_commands: true, blocked: [PUSH] }, { write: () => refused(UNPROCESSABLE, { error: REASON, kind: "invalid", field: "limits.blocked" }) })
  await choose(runs)
  expect([testId("commands-editor")!.querySelector('[role="alert"]')?.textContent, shows("space-edit-failed"), saveButton().disabled]).toEqual([REASON, false, true])
})
