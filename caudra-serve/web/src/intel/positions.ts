import type { Text } from "@codemirror/state"
import type { Position, Range } from "@/intel/schema"

// CodeMirror stores one unit per line break, even with a CRLF lineSeparator.
export function positionAt(doc: Text, offset: number): Position {
  const line = doc.lineAt(Math.max(0, Math.min(offset, doc.length)))
  return { line: line.number - 1, character: Math.max(0, Math.min(offset - line.from, line.length)) }
}

export function offsetAt(doc: Text, position: Position): number {
  const line = doc.line(Math.max(1, Math.min(position.line + 1, doc.lines)))
  return line.from + Math.max(0, Math.min(position.character, line.length))
}

export function visibleRange(doc: Text, range: Range): { from: number; to: number } {
  const from = offsetAt(doc, range.start)
  const to = Math.max(from, offsetAt(doc, range.end))
  if (from !== to || doc.length === 0) return { from, to }
  if (from === doc.length) return { from: from - ((doc.sliceString(Math.max(0, from - 2), from).codePointAt(0) ?? 0) > 0xffff ? 2 : 1), to }
  const point = doc.sliceString(from, from + 2).codePointAt(0) ?? 0
  return { from, to: Math.min(doc.length, from + (point > 0xffff ? 2 : 1)) }
}
