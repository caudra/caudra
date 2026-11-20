const QUERY_ARG = "query"
const OBJECTIVE_ARG = "objective"

function jsonObject(text: string): Record<string, unknown> | null {
  try {
    const parsed: unknown = JSON.parse(text)
    return typeof parsed === "object" && parsed !== null && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null
  } catch {
    return null
  }
}

/** The arguments a workflow starts with, read as `/workflow <name> <text>` reads
 * them: none without text, a JSON object as it is, else the text as its query
 * and objective. */
export function workflowArgs(text: string): Record<string, unknown> | undefined {
  const trimmed = text.trim()
  if (trimmed === "") return undefined
  return jsonObject(trimmed) ?? { [QUERY_ARG]: trimmed, [OBJECTIVE_ARG]: trimmed }
}
