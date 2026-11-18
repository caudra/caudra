import { describe, expect, test } from "bun:test"
import type { CreateElicitationRequest, ElicitationSchema } from "@agentclientprotocol/sdk"

import { draftsOf, fieldsOf, submission, type Drafts } from "@/chat/form"

/** The `elicitation/create` frame `caudra serve` sent when a stdio MCP server
 * asked for a form with every kind of field, recorded with the fake provider. */
const RECORDED = new URL("../../../src/chat/fixtures/form.json", import.meta.url)

async function recordedSchema(): Promise<ElicitationSchema> {
  const frame = (await Bun.file(RECORDED).json()) as { params: CreateElicitationRequest & { requestedSchema: ElicitationSchema } }
  return frame.params.requestedSchema
}

const FILLED: Drafts = {
  branch: "main",
  count: "4",
  ratio: "0.25",
  env: "prod",
  labels: ["y"],
}

describe("a recorded MCP form", () => {
  test("starts from the schema's defaults", async () => {
    const drafts = draftsOf(fieldsOf(await recordedSchema()))

    expect(drafts).toEqual({
      branch: "",
      confirm: true,
      count: "3",
      env: "",
      labels: [],
      ratio: "",
      region: "eu",
      tags: ["a"],
    })
  })

  test("sends each value with its schema's JSON type", async () => {
    const fields = fieldsOf(await recordedSchema())

    const sent = submission(fields, { ...draftsOf(fields), ...FILLED })

    expect(sent).toEqual({
      content: {
        branch: "main",
        confirm: true,
        count: 4,
        env: "prod",
        labels: ["y"],
        ratio: 0.25,
        region: "eu",
        tags: ["a"],
      },
    })
  })

  test("names every field to fix before it sends", async () => {
    const fields = fieldsOf(await recordedSchema())

    const sent = submission(fields, { ...draftsOf(fields), count: "2.5", ratio: "2" })

    expect(sent).toEqual({
      errors: { branch: "Required", count: "Enter a whole number", ratio: "At most 1", env: "Required" },
    })
  })

  test("leaves out an optional field left empty", async () => {
    const fields = fieldsOf(await recordedSchema())

    const sent = submission(fields, { ...draftsOf(fields), ...FILLED, ratio: "", labels: [] })

    expect("content" in sent && Object.keys(sent.content)).not.toContain("ratio")
    expect("content" in sent && Object.keys(sent.content)).not.toContain("labels")
  })
})

/** Backtracks twice over for every `a` a near-match adds, as a server's
 * pattern may, and never finishes on a long one. */
const CATASTROPHIC_PATTERN = "^(a+)+$"
const NEAR_MATCH = `${"a".repeat(30)}!`
const NOT_AN_OPTION = "Pick one of the options"

function schemaOf(json: string): ElicitationSchema {
  return JSON.parse(json) as ElicitationSchema
}

describe("a form a server wrote", () => {
  test("never reads a server's pattern, leaving the check to the server", () => {
    let patternReads = 0
    const name = { type: "string", default: NEAR_MATCH }
    Object.defineProperty(name, "pattern", {
      enumerable: true,
      get: () => {
        patternReads++
        return CATASTROPHIC_PATTERN
      },
    })
    const fields = fieldsOf({ type: "object", properties: { name } } as ElicitationSchema)

    const sent = submission(fields, draftsOf(fields))

    expect(patternReads).toBe(0)
    expect(sent).toEqual({ content: { name: NEAR_MATCH } })
  })

  test("starts from no default outside the options, and never sends one", () => {
    const fields = fieldsOf(
      schemaOf(`{"type": "object", "properties": {
        "region": {"type": "string", "enum": ["eu", "us"], "default": "mars"},
        "tags": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}, "default": ["a", "z"]}
      }}`)
    )

    expect(draftsOf(fields)).toEqual({ region: "", tags: ["a"] })
    expect(submission(fields, draftsOf(fields))).toEqual({ content: { tags: ["a"] } })
    expect(submission(fields, { region: "mars", tags: ["z"] })).toEqual({
      errors: { region: NOT_AN_OPTION, tags: NOT_AN_OPTION },
    })
  })

  test("keeps fields named like object internals as plain fields", () => {
    const fields = fieldsOf(
      schemaOf(`{"type": "object", "required": ["constructor"], "properties": {
        "__proto__": {"type": "array", "items": {"enum": ["a"]}, "default": ["a"]},
        "constructor": {"type": "string"}
      }}`)
    )
    const drafts = draftsOf(fields)

    const refused = submission(fields, drafts)
    const sent = submission(fields, { ...drafts, constructor: "x" })

    expect(Object.keys(drafts)).toEqual(["__proto__", "constructor"])
    expect("errors" in refused && Object.keys(refused.errors)).toEqual(["constructor"])
    expect("content" in sent && JSON.stringify(sent.content)).toBe('{"__proto__":["a"],"constructor":"x"}')
    expect("content" in sent && Array.isArray(sent.content)).toBe(false)
  })
})
