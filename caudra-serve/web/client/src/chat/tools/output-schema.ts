import { isOpen } from "@/chat/calls"
import { isTool } from "@/chat/child-calls"
import type { ToolCallState } from "@/chat/types"

export const STRUCTURED_OUTPUT_TOOL = "structured_output"
const TASK_TOOL = "task"
const OUTPUT_SCHEMA_KEY = "output_schema"
/** How many of a schema's fields its summary names before it counts the rest. */
export const SCHEMA_FIELDS_SHOWN = 6
const REQUIRED_MARK = "*"
const SHAPE_MARKS: Readonly<Record<string, string>> = { array: "[]", object: "{}" }
const FIELD_SEPARATOR = ", "
const LINE_BREAK = "\n"

type Call = Pick<ToolCallState, "toolName" | "structured" | "execution" | "rawInput">

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** The object a child returned through its result tool, once its arguments are whole. */
export function returnedResult(call: Call): Record<string, unknown> | null {
  if (!isTool(call, STRUCTURED_OUTPUT_TOOL) || call.execution === "drafting") return null
  return isRecord(call.rawInput) ? call.rawInput : null
}

/** The last `lines` of the result a child's result call writes, while that call is open. */
export function returningTail(call: Call, lines: number): string | null {
  if (!isTool(call, STRUCTURED_OUTPUT_TOOL) || !isOpen(call.execution)) return null
  const preview = call.structured?.preview
  if (!preview || "deferred" in preview || !preview.body) return null
  return preview.body.split(LINE_BREAK).slice(-lines).join(LINE_BREAK)
}

/** The schema a task call asked its child's result to follow. */
export function outputSchemaOf(call: Pick<ToolCallState, "toolName" | "structured" | "rawInput">): Record<string, unknown> | null {
  if (!isTool(call, TASK_TOOL) || !isRecord(call.rawInput)) return null
  const schema = call.rawInput[OUTPUT_SCHEMA_KEY]
  return isRecord(schema) ? schema : null
}

/** The fields a schema's result carries, in the order it declares them, as
 * the TUI names them: `answer*, files[], meta{}`, a required one starred, the
 * rest counted past the first few. `null` for a schema that names no fields. */
export function schemaFields(schema: Record<string, unknown>): string | null {
  const properties = schema.properties
  if (!isRecord(properties)) return null
  const names = Object.keys(properties)
  if (names.length === 0) return null
  const required = new Set(Array.isArray(schema.required) ? schema.required.filter((name) => typeof name === "string") : [])
  const fields = names.slice(0, SCHEMA_FIELDS_SHOWN).map((name) => {
    const field = properties[name]
    const type = isRecord(field) && typeof field.type === "string" ? field.type : ""
    return `${name}${SHAPE_MARKS[type] ?? ""}${required.has(name) ? REQUIRED_MARK : ""}`
  })
  const hidden = names.length - SCHEMA_FIELDS_SHOWN
  if (hidden > 0) fields.push(`+${hidden} more`)
  return fields.join(FIELD_SEPARATOR)
}
