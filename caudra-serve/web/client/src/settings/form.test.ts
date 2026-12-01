import { describe, expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import type { NodeInstance } from "@/nodes/api"
import type { Envelope, SettingField, SettingsSchema, Stored } from "@/settings/api"
import {
  aboveMax,
  codeSpans,
  belowMin,
  DUPLICATE_ITEM,
  EMPTY_SECRET,
  ignoredNote,
  initialInput,
  NOT_A_CHOICE,
  NOT_A_DECIMAL,
  NOT_A_NUMBER,
  OFF,
  ON,
  overrideNote,
  parseInput,
  pendingEdits,
  PENDING_KIND,
  saveFailure,
  savedNotice,
  SECRET_SET,
  SECRET_UNSET,
  secretState,
  segmented,
  shownDefault,
  storedText,
  summaryOf,
  changesNothing,
  STALE,
  unsentDrafts,
  type Draft,
  type Input,
} from "@/settings/form"

const REVISION = "abc"
const CANARY = "sk-canary-77"
const REFERENCE = "{env:EXA_API_KEY}"
const MIN = 2
const MAX = 20
const VARIABLE = "CAUDRA_ENABLE_UPDATE_CHECK"
const PENDING_MESSAGE = "caudra.toml cannot be saved until it is upgraded"
const INVALID_MESSAGE = "Some changes do not fit their keys, so none was saved"
const WRONG_KIND = "This key takes a whole number."

function field(changes: Partial<SettingField>): SettingField {
  return {
    key: "ui.key", name: "key", kind: "text", default: null, default_text: null, min: null, max: null, choices: [], env: null,
    env_overrides: true, description: "", secret: false, scope: "both", applies: "now", ...changes,
  }
}

function envelope(changes: Partial<Envelope>): Envelope {
  return { stored: null, effective: null, source: "default", locked_by: null, revision: REVISION, applies: "now", env_invalid: false, ...changes }
}

const NUMBER = field({ key: "storage.max", kind: "integer", min: MIN, max: MAX })
const DECIMAL = field({ key: "agent.ratio", kind: "float", min: MIN, max: MAX })
const CHOICE = field({ key: "ui.theme", kind: "choice", choices: ["dark", "light"] })
const LIST = field({ key: "agent.targets", kind: "list", choices: ["project", "local"] })
const FREE_LIST = field({ key: "web.hosts", kind: "list" })
const SWITCH = field({ key: "ui.update_check", kind: "bool", default: true, env: VARIABLE })
const SECRET = field({ key: "websearch.exa.api_key", secret: true })
const SCHEMA: SettingsSchema = {
  version: 1,
  sections: [{ id: "ui", title: "UI", tables: [{ path: ["ui"], docs: "", fields: [NUMBER, CHOICE, SWITCH, SECRET] }] }],
}

describe("parseInput", () => {
  test.each<[SettingField, Input, unknown]>([
    [NUMBER, "12", { value: 12 }],
    [NUMBER, " 2 ", { value: MIN }],
    [NUMBER, "2.5", { error: NOT_A_NUMBER }],
    [NUMBER, "", { error: NOT_A_NUMBER }],
    [NUMBER, "1", { error: belowMin(MIN) }],
    [NUMBER, "21", { error: aboveMax(MAX) }],
    [DECIMAL, "2.5", { value: 2.5 }],
    [DECIMAL, "Infinity", { error: NOT_A_DECIMAL }],
    [DECIMAL, "", { error: NOT_A_DECIMAL }],
    [CHOICE, "light", { value: "light" }],
    [CHOICE, "blue", { error: NOT_A_CHOICE }],
    [LIST, ["local", " project "], { value: ["local", "project"] }],
    [LIST, ["elsewhere"], { error: NOT_A_CHOICE }],
    [FREE_LIST, ["a", "", "a"], { error: DUPLICATE_ITEM }],
    [SWITCH, false, { value: false }],
    [SECRET, "", { error: EMPTY_SECRET }],
    [SECRET, REFERENCE, { value: REFERENCE }],
  ])("%o with %o", (shape, input, expected) => {
    expect(parseInput(shape, input)).toEqual(expected as ReturnType<typeof parseInput>)
  })

  test("no message repeats what was typed", () => {
    for (const shape of [NUMBER, DECIMAL, CHOICE]) {
      const parsed = parseInput(shape, CANARY)
      expect("error" in parsed && parsed.error.includes(CANARY)).toBe(false)
    }
  })
})

describe("initialInput", () => {
  test("shows the value in force, else the default", () => {
    expect(initialInput(NUMBER, envelope({ effective: { state: "value", value: 64 } }))).toBe("64")
    expect(initialInput(SWITCH, undefined)).toBe(true)
    expect(initialInput(LIST, envelope({ effective: { state: "value", value: ["local"] } }))).toEqual(["local"])
  })

  test("a secret starts empty, whatever is in force", () => {
    expect(initialInput(SECRET, envelope({ effective: { state: "value", value: CANARY } }))).toBe("")
  })
})

describe("secretState", () => {
  test.each<[Envelope | undefined, string]>([
    [undefined, SECRET_UNSET],
    [envelope({}), SECRET_UNSET],
    [envelope({ stored: { state: "hidden" } }), SECRET_SET],
    [envelope({ effective: { state: "hidden" }, source: "env" }), SECRET_SET],
    [envelope({ stored: { state: "reference", reference: REFERENCE } }), REFERENCE],
  ])("%o reads %s", (shown, expected) => {
    expect(secretState(shown)).toBe(expected)
  })
})

test("an override by the environment names the variable, and the global file's own value needs no note", () => {
  expect(overrideNote(SWITCH, envelope({ source: "env" }))).toContain(VARIABLE)
  expect(overrideNote(SWITCH, envelope({ source: "global" }))).toBeNull()
})

test("a variable the process ignores is named, and one it reads needs no note", () => {
  expect(ignoredNote(SWITCH, envelope({ env_invalid: true }))).toContain(VARIABLE)
  expect(ignoredNote(SWITCH, envelope({ source: "env" }))).toBeNull()
})

test("a save keeps each draft changed while it was on its way", () => {
  const sent: Draft = { op: "set", input: false }
  const retyped: Draft = { op: "set", input: "12" }
  const added: Draft = { op: "unset" }
  const submitted = { [SWITCH.key]: sent, [NUMBER.key]: { op: "set", input: "1" } as Draft }

  const left = unsentDrafts({ [SWITCH.key]: sent, [NUMBER.key]: retyped, [CHOICE.key]: added }, submitted)

  expect(left).toEqual({ [NUMBER.key]: retyped, [CHOICE.key]: added })
})

test("pending edits follow the schema, reset what is unset, and hold back what does not fit", () => {
  const { edits, problems } = pendingEdits(SCHEMA, {
    [SWITCH.key]: { op: "set", input: false },
    [NUMBER.key]: { op: "set", input: "1" },
    [CHOICE.key]: { op: "unset" },
    [SECRET.key]: { op: "set", input: REFERENCE },
  })

  expect(edits).toEqual([
    { op: "unset", key: CHOICE.key },
    { op: "set", key: SWITCH.key, value: false },
    { op: "set", key: SECRET.key, value: REFERENCE },
  ])
  expect(problems).toEqual({ [NUMBER.key]: belowMin(MIN) })
})

describe("saveFailure", () => {
  const edits = [
    { op: "set" as const, key: SWITCH.key, value: false },
    { op: "set" as const, key: NUMBER.key, value: CANARY },
    { op: "unset" as const, key: "ui.gone" },
  ]

  test("a stale revision asks to reload", () => {
    expect(saveFailure(new Refused("changed", 412, { error: "changed", kind: "stale_revision" }), edits)).toEqual({ kind: "stale", message: STALE })
  })

  test("a file waiting for its upgrade says so", () => {
    const refused = new Refused(PENDING_MESSAGE, 409, { error: PENDING_MESSAGE, kind: PENDING_KIND })
    expect(saveFailure(refused, edits)).toEqual({ kind: "pending", message: PENDING_MESSAGE })
  })

  test("refused values are named by key, an unknown one by its place", () => {
    const details = {
      error: INVALID_MESSAGE,
      kind: "invalid",
      errors: [
        { index: 1, key: NUMBER.key, kind: "wrong_kind", message: WRONG_KIND },
        { index: 2, key: null, kind: "unknown_key", message: WRONG_KIND },
      ],
    }
    expect(saveFailure(new Refused(INVALID_MESSAGE, 422, details), edits)).toEqual({
      kind: "invalid",
      message: INVALID_MESSAGE,
      problems: { [NUMBER.key]: WRONG_KIND, "ui.gone": WRONG_KIND },
    })
  })
})

describe("savedNotice", () => {
  const instance = { instance: "i", process_kind: "tui", pid: 42 } as NodeInstance

  test("a change that applies at once needs nothing", () => {
    expect(savedNotice({ revision: REVISION, changed: [{ key: SWITCH.key, applies: "now" }] }, [instance])).toBeNull()
  })

  test("a restart names each running process", () => {
    const notice = savedNotice({ revision: REVISION, changed: [{ key: SWITCH.key, applies: "now" }, { key: NUMBER.key, applies: "restart" }] }, [instance])
    expect(notice).toContain("Restart")
    expect(notice).toContain("pid 42")
  })

  test("a change for new sessions says so", () => {
    expect(savedNotice({ revision: REVISION, changed: [{ key: SWITCH.key, applies: "new_session" }] }, [])).toContain("New sessions")
  })
})

test.each<[string, Stored, string]>([
  ["a list joins its items", { state: "value", value: ["a", "b"] }, "a, b"],
  ["a switch reads on", { state: "value", value: true }, ON],
  ["a switch reads off", { state: "value", value: false }, OFF],
  ["a number reads as written", { state: "value", value: 2.5 }, "2.5"],
  ["a secret's reference shows as written", { state: "reference", reference: REFERENCE }, REFERENCE],
  ["a hidden secret shows only that it is set", { state: "hidden" }, SECRET_SET],
])("what a project file sets reads plainly: %s", (_, stored, shown) => {
  expect(storedText(stored)).toBe(shown)
})

test.each<[string, string[], boolean]>([
  ["a few short choices fit a row of buttons", ["auto", "on", "off"], true],
  ["five choices take a menu", ["a", "b", "c", "d", "e"], false],
  ["long choices take a menu", ["relay_without_udp", "websocket_only"], false],
])("%s", (_, choices, expected) => {
  expect(segmented(field({ kind: "choice", choices }))).toBe(expected)
})

test.each<[string, string, { text: string; code: boolean }[]]>([
  ["code between backticks", "Set `auto` here", [{ text: "Set ", code: false }, { text: "auto", code: true }, { text: " here", code: false }]],
  ["a backtick left open keeps the text whole", "a ` b", [{ text: "a ` b", code: false }]],
])("a description splits into %s", (_, text, spans) => {
  expect(codeSpans(text)).toEqual(spans)
})

test.each<[string | null, string | null]>([["[]", null], ["", null], [null, null], ["auto", "auto"]])("the default %p shows as %p", (text, shown) => {
  expect(shownDefault(field({ default_text: text }))).toBe(shown)
})

test.each<[string, string, string]>([
  ["One sentence only.", "One sentence only.", ""],
  ["Pick auto or off. Auto reads `TERM`. Off never does.", "Pick auto or off.", "Auto reads `TERM`. Off never does."],
  ["Reads `a. B` first. Then more.", "Reads `a. B` first.", "Then more."],
  ["Splits nothing inside `code. Like` this", "Splits nothing inside `code. Like` this", ""],
])("the description %p shows %p first", (text, summary, rest) => {
  expect(summaryOf(text)).toEqual({ summary, rest })
})

test.each<[Draft, boolean]>([
  [{ op: "set", input: true }, true],
  [{ op: "set", input: false }, false],
  [{ op: "unset" }, false],
])("a switch drafted as %p changes nothing: %p", (draft, same) => {
  expect(changesNothing(field({ kind: "bool" }), envelope({ effective: { state: "value", value: true } }), draft)).toBe(same)
})

test("a secret's replacement always changes it", () => {
  expect(changesNothing(field({ secret: true }), undefined, { op: "set", input: "" })).toBe(false)
})
