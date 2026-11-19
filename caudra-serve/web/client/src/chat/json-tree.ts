export type Container = Record<string, unknown> | unknown[]

/** A piece of what a snippet printed: its text as printed, and the value it
 * holds where the whole piece is a JSON object or array. */
interface Piece {
  text: string
  value: Container | null
}

export function isContainer(value: unknown): value is Container {
  return value !== null && typeof value === "object"
}

/** The keys of `value` one at a time, so a caller that stops early never lists them all. */
export function* keysOf(value: Container): Generator<number | string> {
  if (Array.isArray(value)) {
    for (let index = 0; index < value.length; index++) yield index
    return
  }
  for (const key in value) {
    if (Object.hasOwn(value, key)) yield key
  }
}

/** `text` parsed when it is one whole nonempty object or array. Empty
 * containers and scalars read better as text. */
export function jsonTree(text: string): Container | null {
  const trimmed = text.trim()
  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) return null
  try {
    const value: Container = JSON.parse(trimmed)
    return keysOf(value).next().done ? null : value
  } catch {
    return null
  }
}

/** `stdout` split into the lines that each hold a JSON value and the text
 * between them, or kept whole when it is one value, as a pretty print is.
 * Each piece keeps its spelling, whitespace included, for the raw view. */
export function printedPieces(stdout: string): Piece[] {
  const whole = jsonTree(stdout)
  if (whole) return [{ text: stdout, value: whole }]
  const pieces: Piece[] = []
  let textStart = 0
  let lineStart = 0
  while (lineStart < stdout.length) {
    const newline = stdout.indexOf("\n", lineStart)
    const lineEnd = newline < 0 ? stdout.length : newline + 1
    const line = stdout.slice(lineStart, lineEnd)
    const value = jsonTree(line)
    if (value) {
      if (textStart < lineStart) pieces.push({ text: stdout.slice(textStart, lineStart), value: null })
      pieces.push({ text: line, value })
      textStart = lineEnd
    }
    lineStart = lineEnd
  }
  if (textStart < stdout.length) pieces.push({ text: stdout.slice(textStart), value: null })
  return pieces
}
