import type { Parser } from "@lezer/common"

import { toolOutputSchema, type CodeCall, type ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { lastTurn } from "@/chat/turns"
import type { ChatSession, ToolItem } from "@/chat/types"
import { nodeOf, type NodeId } from "@/lib/node"
import { resolvePath } from "@/lib/paths"
import { linkedFile } from "@/media/editors"
import type { DrawingOutput } from "@/media/schema"
import { sessionDrafts, sessionDrawingDrafts } from "./draft"

/** The modules whose calls a `code` snippet makes to work on workbooks and drawings, and the members
 * of each that write the file they name. */
const SHEET_MODULE = "sheet"
const DRAWING_MODULE = "drawing"
const WRITES: Readonly<Record<string, ReadonlySet<string>>> = {
  [SHEET_MODULE]: new Set(["create", "write", "set", "format"]),
  [DRAWING_MODULE]: new Set(["create", "add", "update", "delete"]),
}
const RUNNING: CodeCall["status"] = "running"
/** A call that runs, past any approval it needed, or ran. */
const ACCEPTED: ReadonlySet<CodeCall["status"]> = new Set([RUNNING, "success"])
const PATH_FIELD = "path"
const BOOK_FIELD = "book"
const MAX_DEPTH = 8
const NO_WRITES: readonly Written[] = []
const CREATE: DrawingOutput["action"] = "create"

/** A file a call of `module` wrote or writes: its absolute path, the stored version it left, once it
 * answered, and whether the call runs now. */
interface Written {
  module: string
  path: string
  version: string | null
  running: boolean
}

/** The files each call wrote, read once per version of the call and the session's directory. */
const written = new WeakMap<ToolItem, { cwd: string | null; writes: readonly Written[] }>()

/** A workbook or drawing file a view shows: its absolute path, and the node whose disk holds it. */
export interface SheetFile {
  path: string
  node?: NodeId
}

/** The session that writes the workbook `file` now: a `sheet` call of its running turn that was let
 * through writes the file, by its path or by a link to it, until that call ends, or a snippet the
 * model is still writing drafts a write to it. Null while none does. Without `parser`, drafts count
 * for nothing. */
export function agentEditing(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile, parser: Parser | undefined): string | null {
  return runningOn(sessions, file, (session) => writes(session, SHEET_MODULE, file.path) || (parser !== undefined && drafts(session, file.path, parser)))
}

/** The session that writes the drawing `file` now: a `drawing` call of its running turn that was let
 * through writes the file, by its path or by a link to it, until that call ends, or a snippet the
 * model is still writing names the file in a `drawing` call that writes. Null while none does.
 * Without `parser`, drafts count for nothing. */
export function agentDrawing(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile, parser: Parser | undefined): string | null {
  return runningOn(sessions, file, (session) => writes(session, DRAWING_MODULE, file.path) || (parser !== undefined && drawingDrafts(session, file.path, parser)))
}

/** The versions of the drawing `file` that `drawing` calls of any turn the page holds of a session on
 * the node that holds the file left, so a file the page sees at such a version late, after the next
 * turn started, still counts as the agent's: each by a key that names the session, the call, the
 * write, and the version. */
export function agentWrites(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile): Map<string, string> {
  const node = nodeOf(file)
  const versions = new Map<string, string>()
  for (const session of Object.values(sessions)) {
    if (session.node !== node) continue
    for (const id of session.turns.order)
      for (const item of toolItems(session, session.turns.byId[id].items))
        writtenBy(item, session.cwd).forEach((write, index) => {
          if (write.module === DRAWING_MODULE && write.version !== null && sameFile(node, write.path, file.path)) versions.set(JSON.stringify([session.id, item.id, index, write.version]), write.version)
        })
  }
  return versions
}

/** The writes of `writes`, as `agentWrites` lists them, that an editor takes along with `keys`: each of
 * those, and each write its session made of the file before it, a version the file has since left
 * behind, so a file back at that version later is another writer's. */
export function takenWith(writes: ReadonlyMap<string, string>, keys: readonly string[]): string[] {
  const sessionOf = (key: string) => (JSON.parse(key) as [string])[0]
  const order = [...writes.keys()]
  const last = new Map<string, number>()
  for (const key of keys) last.set(sessionOf(key), Math.max(last.get(sessionOf(key)) ?? -1, order.indexOf(key)))
  return order.filter((key, index) => index <= (last.get(sessionOf(key)) ?? -1))
}

/** The session that runs a turn on the node that holds `file`, which may yet answer with a version of
 * the file the page sees first. Null while none does. */
export function agentTurn(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile): string | null {
  return runningOn(sessions, file, () => true)
}

function runningOn(sessions: Readonly<Record<string, ChatSession>>, file: SheetFile, writes: (session: ChatSession) => boolean): string | null {
  const node = nodeOf(file)
  for (const session of Object.values(sessions)) {
    if (session.turn !== null && session.node === node && writes(session)) return session.id
  }
  return null
}

/** The tool calls of `session`'s latest turn. */
function turnItems(session: ChatSession): ToolItem[] {
  return toolItems(session, lastTurn(session.turns)?.items ?? [])
}

function toolItems({ entities }: ChatSession, keys: readonly string[]): ToolItem[] {
  return keys.flatMap((key) => {
    const item = entities[key]
    return item?.type === "tool" ? [item] : []
  })
}

/** Whether a call of `session`'s latest turn writes `path` through `module` now. */
function writes(session: ChatSession, module: string, path: string): boolean {
  return turnItems(session).some((item) => isOpen(item.call.execution) && writtenBy(item, session.cwd).some((write) => write.module === module && write.running && sameFile(session.node, write.path, path)))
}

function drafts(session: ChatSession, path: string, parser: Parser): boolean {
  return sessionDrafts(session, parser).some(({ writes }) => writes.some(({ book }) => "path" in book && sameFile(session.node, resolvePath(book.path, session.cwd), path)))
}

function drawingDrafts(session: ChatSession, path: string, parser: Parser): boolean {
  return sessionDrawingDrafts(session, parser).some((named) => sameFile(session.node, resolvePath(named, session.cwd), path))
}

/** Whether the paths `named` and `path` on `node` lead to the same file, as far as calls told. */
function sameFile(node: NodeId, named: string | null, path: string): boolean {
  return named !== null && linkedFile(node, named) === linkedFile(node, path)
}

function writtenBy(item: ToolItem, cwd: string | null): readonly Written[] {
  const known = written.get(item)
  if (known?.cwd === cwd) return known.writes
  const output = item.call.structured?.output
  const writes = output === undefined || "deferred" in output ? NO_WRITES : writtenIn(output, cwd, 0)
  written.set(item, { cwd, writes })
  return writes
}

function writtenIn(output: ToolOutput, cwd: string | null, depth: number): Written[] {
  if (depth > MAX_DEPTH) return []
  const nested = (value: unknown) => {
    const parsed = toolOutputSchema.safeParse(value)
    return parsed.success ? writtenIn(parsed.data, cwd, depth + 1) : []
  }
  if ("Code" in output) return (output.Code.calls ?? []).flatMap((call) => (Object.hasOwn(WRITES, call.server) ? moduleWrite(call, cwd) : nested(call.hosted?.output)))
  if ("Batch" in output) return output.Batch.entries.flatMap((entry) => nested(entry.output))
  return []
}

/** The file a `sheet` or `drawing` call writes, if it writes one and was let through: the file it
 * wrote, with the version it stored, once it answered, which for a workbook is a copy when the
 * original holds features a save would drop; else the file its input names. */
function moduleWrite(call: CodeCall, cwd: string | null): Written[] {
  if (!WRITES[call.server].has(call.tool) || !ACCEPTED.has(call.status)) return []
  const answered = toolOutputSchema.safeParse(call.hosted?.output)
  const sheet = answered.success && "Sheet" in answered.data ? answered.data.Sheet : null
  const drawing = answered.success && "Drawing" in answered.data ? answered.data.Drawing : null
  if (drawing !== null && leftUnchanged(drawing)) return []
  const output = sheet ?? drawing
  if (output !== null) return [{ module: call.server, path: output.path, version: output.media.sha256, running: false }]
  const named = inputPath(call.input)
  const path = named === null ? null : resolvePath(named, cwd)
  return path === null ? [] : [{ module: call.server, path, version: null, running: call.status === RUNNING }]
}

/** Whether a `drawing` call that answered `output` found the drawing as it leaves it, as an edit that
 * changes no element does, which writes nothing and so leaves no version of its own. */
function leftUnchanged({ action, added, updated, removed, more }: DrawingOutput): boolean {
  return action !== CREATE && !added?.length && !updated?.length && !removed?.length && !more
}

/** The path a `sheet` or `drawing` call's input names: `path`, or `book` as a path or as the handle `create`
 * and `open` return. */
function inputPath(input: unknown): string | null {
  if (typeof input !== "object" || input === null) return null
  const fields = input as Record<string, unknown>
  const book = fields[BOOK_FIELD]
  const named = fields[PATH_FIELD] ?? (typeof book === "object" && book !== null ? (book as Record<string, unknown>)[PATH_FIELD] : book)
  return typeof named === "string" ? named : null
}
