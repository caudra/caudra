import { expect, test } from "bun:test"

import type { ToolPreview } from "@/acp/structured"
import type { Execution } from "@/chat/types"

import { outputSchemaOf, returnedResult, returningTail, SCHEMA_FIELDS_SHOWN, schemaFields, STRUCTURED_OUTPUT_TOOL } from "./output-schema"

const NOTHING: ToolPreview = { preview: null, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }
const RESULT = { answer: "42" }
const SCHEMA = { type: "object", properties: { answer: { type: "string" } } }
const BODY = '{\n  "answer": "4\n  "files": ['

const returning = (execution: Execution, rawInput: unknown = RESULT, body: string | null = BODY) => ({
  toolName: STRUCTURED_OUTPUT_TOOL,
  execution,
  rawInput,
  structured: { preview: { ...NOTHING, body } },
})

test.each<[string, Record<string, unknown>, string | null]>([
  ["names each field in order, starring the required ones and marking lists and objects", { properties: { answer: { type: "string" }, files: { type: "array" }, meta: { type: "object" } }, required: ["answer", "files"] }, "answer*, files[]*, meta{}"],
  ["counts the fields past the first few", { properties: Object.fromEntries(Array.from({ length: SCHEMA_FIELDS_SHOWN + 2 }, (_, index) => [`f${index}`, {}])) }, "f0, f1, f2, f3, f4, f5, +2 more"],
  ["names nothing for a schema without fields", { type: "object", properties: {} }, null],
  ["names nothing for a schema of no object", { type: "string" }, null],
])("a schema's summary %s", (_, schema, fields) => {
  expect(schemaFields(schema)).toBe(fields)
})

test.each<[string, string, unknown, typeof SCHEMA | null]>([
  ["a task with a schema asks for it", "task", { output_schema: SCHEMA }, SCHEMA],
  ["a task without one asks for nothing", "task", { description: "Find it" }, null],
  ["a schema that is no object is none", "task", { output_schema: "string" }, null],
  ["another tool asks for nothing", "shell", { output_schema: SCHEMA }, null],
])("%s", (_, toolName, rawInput, schema) => {
  expect(outputSchemaOf({ toolName, rawInput })).toEqual(schema)
})

test.each<[string, ReturnType<typeof returning>, typeof RESULT | null]>([
  ["a result whose arguments are whole is returned", returning("running"), RESULT],
  ["a result still being written is not yet", returning("drafting"), null],
  ["a result that is no object is none", returning("succeeded", ["answer"]), null],
])("%s", (_, call, result) => {
  expect(returnedResult(call)).toEqual(result)
})

test.each<[string, ReturnType<typeof returning>, number, string | null]>([
  ["shows its last lines while it is written", returning("drafting"), 2, '  "answer": "4\n  "files": ['],
  ["shows all of a short one", returning("drafting"), 8, BODY],
  ["shows nothing once it ended", returning("succeeded"), 8, null],
  ["shows nothing before any of it arrived", returning("drafting", RESULT, null), 8, null],
])("a result being returned %s", (_, call, lines, tail) => {
  expect(returningTail(call, lines)).toBe(tail)
})
