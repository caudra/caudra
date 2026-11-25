import type { Parser } from "@lezer/common"

import { toolOutputSchema, type CodeCall, type ToolOutput } from "@/acp/structured"
import { lastTurn } from "@/chat/turns"
import type { ChatSession, ToolItem } from "@/chat/types"
import { nodeOf, type NodeId } from "@/lib/node"
import { resolvePath } from "@/lib/paths"
import { sessionDrafts } from "./draft"

/** The module whose calls a `code` snippet makes to work on workbooks. */
const SHEET_MODULE = "sheet"
const WRITES: ReadonlySet<string> = new Set(["create", "write", "set", "format"])
/** A call that runs, past any approval it needed, or ran. */
const ACCEPTED: ReadonlySet<CodeCall["status"]> = new Set(["running", "success"])
const PATH_FIELD = "path"
const BOOK_FIELD = "book"
const MAX_DEPTH = 8
const NO_PATHS: readonly string[] = []

/** The paths each call wrote, read once per version of the call and the session's directory. */
const written = new WeakMap<ToolItem, { cwd: string | null; paths: readonly string[] }>()

/** A workbook file a view shows: its absolute path, and the node whose disk holds it. */
export interface SheetFile {
  path: string
  node?: NodeId
}

/** The session whose running turn writes the workbook `file`: a `sheet` call of the turn that was
 * let through wrote it or writes it now, or a snippet the model is still writing drafts a write to
 * it. Null while no turn does. Without `parser`, drafts count for nothing. */
export function agentEditing(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile, parser: Parser | undefined): string | null {
  const node = nodeOf(file)
  for (const session of Object.values(sessions)) {
    if (session.turn !== null && session.node === node && (wrote(session, file.path) || (parser !== undefined && drafts(session, file.path, parser))))
      return session.id
  }
  return null
}

function wrote({ entities, turns, cwd }: ChatSession, path: string): boolean {
  return (lastTurn(turns)?.items ?? []).some((key) => {
    const item = entities[key]
    return item?.type === "tool" && writtenBy(item, cwd).includes(path)
  })
}

function drafts(session: ChatSession, path: string, parser: Parser): boolean {
  return sessionDrafts(session, parser).some(({ writes }) => writes.some(({ book }) => "path" in book && resolvePath(book.path, session.cwd) === path))
}

function writtenBy(item: ToolItem, cwd: string | null): readonly string[] {
  const known = written.get(item)
  if (known?.cwd === cwd) return known.paths
  const output = item.call.structured?.output
  const paths = output === undefined || "deferred" in output ? NO_PATHS : writtenIn(output, cwd, 0)
  written.set(item, { cwd, paths })
  return paths
}

function writtenIn(output: ToolOutput, cwd: string | null, depth: number): string[] {
  if (depth > MAX_DEPTH) return []
  const nested = (value: unknown) => {
    const parsed = toolOutputSchema.safeParse(value)
    return parsed.success ? writtenIn(parsed.data, cwd, depth + 1) : []
  }
  if ("Code" in output) return (output.Code.calls ?? []).flatMap((call) => (call.server === SHEET_MODULE ? sheetWrite(call, cwd) : nested(call.hosted?.output)))
  if ("Batch" in output) return output.Batch.entries.flatMap((entry) => nested(entry.output))
  return []
}

/** The absolute path of the workbook a `sheet` call writes, if it writes one and was let through:
 * the file it wrote, once it answered, which is a copy when the original holds features a save
 * would drop, else the file its input names. */
function sheetWrite(call: CodeCall, cwd: string | null): string[] {
  if (!WRITES.has(call.tool) || !ACCEPTED.has(call.status)) return []
  const answered = toolOutputSchema.safeParse(call.hosted?.output)
  if (answered.success && "Sheet" in answered.data) return [answered.data.Sheet.path]
  const named = inputPath(call.input)
  const path = named === null ? null : resolvePath(named, cwd)
  return path === null ? [] : [path]
}

/** The path a `sheet` call's input names: `path`, or `book` as a path or as the handle `create`
 * and `open` return. */
function inputPath(input: unknown): string | null {
  if (typeof input !== "object" || input === null) return null
  const fields = input as Record<string, unknown>
  const book = fields[BOOK_FIELD]
  const named = fields[PATH_FIELD] ?? (typeof book === "object" && book !== null ? (book as Record<string, unknown>)[PATH_FIELD] : book)
  return typeof named === "string" ? named : null
}
