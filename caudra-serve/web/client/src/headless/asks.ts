import type { PermissionOption, PermissionOptionKind } from "@agentclientprotocol/sdk"
import { z } from "zod"

import type { AskAnswer } from "@/acp/connection"
import { BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE, DEFERRED_ANSWER, questionReply } from "@/acp/controls"
import {
  DISMISS,
  DISMISS_HINT,
  LATER,
  LATER_HINT,
  NEXT,
  NEXT_HINT,
  PUT_ASIDE,
  PUT_ASIDE_HINT,
  TIP_DISMISS,
  TIP_LATER,
  TIP_NEXT,
  TIP_PUT_ASIDE,
} from "@/chat/ask-words"
import { breaksUpTo, clipLines, clipText, type Clipped } from "@/chat/budget"
import { askingChild } from "@/chat/children/session"
import { clarification, clarifiedTask, suggestable } from "@/chat/clarify"
import { lineDiff, type DiffLine } from "@/chat/diff"
import { isDeferred, type QuestionAsk } from "@/chat/question"
import { commandOf, inputDiff } from "@/chat/tools/model"
import { ownTool } from "@/chat/tools/registry"
import type { Ask, RequestId } from "@/chat/types"
import type { SpaceId } from "@/spaces/api"
import { sessionFeatures, useApp } from "@/store"

export type Answer = (requestId: RequestId, answer: AskAnswer) => void
export type PermissionAsk = Extract<Ask, { kind: "permission" }>

export const UNTITLED_ASK = "Allow this tool call?"
export const WORKDIR = "Working directory"
export const POSSIBLE_WORKDIRS = "Possible working directories"
export const UNKNOWN_WORKDIR = "Working directory unknown"
export const FINAL_LINE_BREAK = { added: "Adds a line break at the end.", removed: "Removes the line break at the end." } as const
const REJECTS: ReadonlySet<PermissionOptionKind> = new Set(["reject_once", "reject_always"])
const UNSAFE_PREVIEW = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]/u
const UNSAFE_BLOCK = /[\0-\x08\x0b-\x1f\x7f-\x9f\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]/u
const BLANK_LINE = /^[\s\u2800]*$/u
/** About two screens of the sheet's small monospace text. A command longer than this is more
 * than a person reads whole on a phone, so the computer reviews it. */
const MAX_SHEET_LINES = 60
/** Blank lines in a row past which a command could push the rest of it out of view. A script
 * separates its steps with one or two, never more. */
const MAX_BLANK_RUN = 3
const ACCESS_VERBS = new Map([["read", "Read"], ["list", "List"], ["write", "Write"], ["execute", "Run"], ["search", "Search"], ["connect", "Connect to"]])
const KIND_NOUNS = new Map([["file", "file"], ["directory", "folder"], ["url", "web address"], ["command", "command"], ["query", "query"]])
const WORKDIR_ATTRIBUTE = "workdir"
const POSSIBLE_WORKDIRS_ATTRIBUTE = "possible_workdirs"
/** Attributes the server derives from the command or path the sheet shows, for its own
 * matching, so they add nothing a person approves. */
const DERIVED_ATTRIBUTES = new Set(["normalized_command", "confined_read", "opacity", "display_path"])
/** How `permission_scope_summary` in caudra-acp starts its note, and how
 * `shell_permission_scope` in caudra-agent frames a shell scope's working directory. */
const SCOPES_HEADING = "Permission scopes:\n"
/** How `keys_block` in caudra-acp starts the note spelling out the keys a desktop call presses,
 * fenced on the lines around them. */
export const KEYS_HEADING = "Keys:\n\n"
/** The type of the image caudra-acp sends of the screen around a desktop call's target. */
export const PREVIEW_MIME = "image/png"
const SCOPE_WORKDIR = " # caudra-workdir["
const SCOPE_FRAME = " # caudra-frame["
const FRAME_LENGTH = /^(\d+)\]$/
/** The questions the TUI's permission prompt asks about Caudra's own tools, by the targets they reach. */
export const SHELL_QUESTION = "Allow shell command?"
export const SHELL_BATCH_QUESTION = "Allow shell commands?"
export const EDIT_QUESTION = "Allow editing a file?"
const KIND_QUESTIONS = new Map([["url", "Allow fetching a web page?"], ["query", "Allow a web search?"]])
const ACCESS_QUESTIONS = new Map([["write", EDIT_QUESTION], ["list", "Allow listing a folder?"], ["search", "Allow searching files?"]])
const READ_QUESTION = "Allow reading a file?"
const FILE_KINDS = new Set(["file", "directory"])

export function safePreview(value: unknown): boolean {
  if (typeof value === "string") return !UNSAFE_PREVIEW.test(value)
  if (typeof value === "number") return !Number.isInteger(value) || Number.isSafeInteger(value)
  return !value || typeof value !== "object" || Object.entries(value).every(([key, item]) => safePreview(key) && safePreview(item))
}

/** Where the call runs when it is not this machine, as the server names it:
 * the computer, what it booted from and what it can reach. */
export function permissionPlace(toolCall: PermissionAsk["toolCall"]): string | null {
  const meta = toolCall._meta?.caudra
  const place = meta && typeof meta === "object" && "permissionPlace" in meta ? meta.permissionPlace : null
  return typeof place === "string" && place.trim() && safePreview(place) ? place : null
}

const spaceBlockSchema = z.object({ spaceBlock: z.object({ space: z.string(), tool: z.string().refine(safePreview) }) })

/** The space whose limits could block the call from now on, and the name they would block it by. */
export function spaceBlock(toolCall: PermissionAsk["toolCall"]): { space: SpaceId; tool: string } | null {
  return spaceBlockSchema.safeParse(toolCall._meta?.caudra).data?.spaceBlock ?? null
}

/** One target the call reaches: how and what kind, then the target itself,
 * which a command may spread over lines, and what else a person needs to
 * know about it, such as where it runs. */
export interface PermissionTarget {
  heading: string
  target: Clipped<string>
  lineCount: number
  details: string[]
}

/** A scope the server named that no target shows: the scope, and the working
 * directory a shell scope runs in. */
export interface PermissionScope {
  scope: Clipped<string>
  lineCount: number
  workdir: string | null
}

/** A target as the server sent it, its `shown.details` without its working directory,
 * which the sheet may show once for every command. */
interface ReadTarget {
  shown: PermissionTarget
  access: string
  kind: string
  value: string
  workdir: string | null
}

/** How many lines a sheet says a block spans, where it spans more than one. */
export function linesNote(lineCount: number): string | null {
  return lineCount > 1 ? `${lineCount} lines` : null
}

function lineCountOf(clipped: Clipped<string>): number {
  return clipped.shown.split("\n").length + clipped.hidden
}

/** The working directories a `possible_workdirs` attribute names, empty where
 * the server could not tell, or null where it does not read as the server writes it. */
function possibleWorkdirs(value: string): string[] | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(value)
  } catch {
    return null
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null
  const { kind, symbolic_paths: paths, ...extra } = parsed as Record<string, unknown>
  if (Object.keys(extra).length > 0) return null
  if (kind === "unknown") return paths === undefined ? [] : null
  const named = kind === "known" && Array.isArray(paths) && paths.length > 0 && paths.every((path) => typeof path === "string" && path.trim() !== "" && safePreview(path))
  return named ? (paths as string[]) : null
}

function workdirLine(workdir: string): string {
  return `${WORKDIR}: ${workdir}`
}

/** The lines a target's attributes other than its working directory add to
 * the sheet: those it does not derive from what the sheet shows, or null for
 * one the sheet cannot word. */
function detailsOf(attributes: Record<string, string>): string[] | null {
  const workdir = attributes[WORKDIR_ATTRIBUTE]
  const details: string[] = []
  for (const [key, value] of Object.entries(attributes)) {
    if (key === WORKDIR_ATTRIBUTE || DERIVED_ATTRIBUTES.has(key)) continue
    if (key !== POSSIBLE_WORKDIRS_ATTRIBUTE) {
      details.push(`${key}: ${value}`)
      continue
    }
    const possible = possibleWorkdirs(value)
    if (possible === null) return null
    if (possible.length === 0) details.push(UNKNOWN_WORKDIR)
    else if (possible.length > 1 || possible[0] !== workdir) details.push(`${POSSIBLE_WORKDIRS}: ${possible.join(", ")}`)
  }
  return details
}

function targetOf(value: unknown): ReadTarget | null {
  if (!value || typeof value !== "object") return null
  const { target, access, kind, attributes, ...extra } = value as Record<string, unknown>
  const verb = typeof access === "string" ? ACCESS_VERBS.get(access) : undefined
  const noun = typeof kind === "string" ? KIND_NOUNS.get(kind) : undefined
  if (Object.keys(extra).length > 0 || verb === undefined || noun === undefined) return null
  if (typeof target !== "string" || !target.trim() || !(kind === "command" ? safeBlock(target) : safePreview(target))) return null
  if (attributes != null && (typeof attributes !== "object" || Array.isArray(attributes) || !Object.values(attributes).every((a) => typeof a === "string") || !safePreview(attributes))) return null
  const named = (attributes ?? {}) as Record<string, string>
  const details = detailsOf(named)
  if (details === null) return null
  const clipped = clipText(target, 1)
  const shown = { heading: `${verb} ${noun}`, target: clipped, lineCount: lineCountOf(clipped), details }
  return { shown, access: access as string, kind: kind as string, value: target, workdir: named[WORKDIR_ATTRIBUTE] ?? null }
}

/** A target as the sheet shows it, with its working directory unless the action shows it. */
function shownTarget({ shown, workdir }: ReadTarget, shared: string | null): PermissionTarget {
  return workdir === null || workdir === shared ? shown : { ...shown, details: [workdirLine(workdir), ...shown.details] }
}

/** The working directory of every command the sheet shows, its action's and
 * each target's and scope's, where they all name the same one, which the sheet
 * then shows once under the action. */
function sharedWorkdir(action: PermissionAction | null, targets: readonly ReadTarget[], scopes: readonly { workdir: string | null }[]): string | null {
  if (action?.kind !== "command") return null
  const shared = action.workdir ?? targets.find(({ workdir }) => workdir !== null)?.workdir ?? null
  const sharing = targets.every(({ kind, workdir }) => workdir === shared || (workdir === null && kind !== "command")) && scopes.every(({ workdir }) => workdir === null || workdir === shared)
  return sharing ? shared : null
}

/** Whether `target` runs the command the action shows, where the action
 * shows, and says nothing more. */
function repeatsAction({ shown, access, kind, value, workdir }: ReadTarget, command: string | null, actionWorkdir: string | null): boolean {
  return kind === "command" && access === "execute" && value === command && workdir === actionWorkdir && shown.details.length === 0
}

/** How the TUI's permission prompt asks about a call of Caudra's own tools,
 * by the targets it reaches, or null where it asks by the tool's name. */
function question(reached: readonly ReadTarget[], shownCommands: number): string | null {
  if (reached.some(({ kind }) => kind === "command")) return shownCommands > 1 ? SHELL_BATCH_QUESTION : SHELL_QUESTION
  const first = reached[0]
  if (first === undefined) return null
  return KIND_QUESTIONS.get(first.kind) ?? ACCESS_QUESTIONS.get(first.access) ?? (FILE_KINDS.has(first.kind) ? READ_QUESTION : null)
}

/** Whether `text` reads as it is in a block that keeps its line breaks and tabs. */
function safeBlock(text: string): boolean {
  return !UNSAFE_BLOCK.test(text)
}

/** Whether a sheet shows `text` in full view: few enough lines, and no run of
 * blank lines long enough to push the rest of it out of sight. */
function readable(text: string): boolean {
  if (breaksUpTo(text, MAX_SHEET_LINES) >= MAX_SHEET_LINES) return false
  let blank = 0
  for (const line of text.split("\n")) {
    blank = BLANK_LINE.test(line) ? blank + 1 : 0
    if (blank > MAX_BLANK_RUN) return false
  }
  return true
}

function uncut(clipped: { hidden: number; uncounted: boolean } | null): boolean {
  return clipped === null || (clipped.hidden === 0 && !clipped.uncounted)
}

/** What the call would do, in the form a small screen shows best: a shell
 * command with its working directory, or the change a file tool would make,
 * with whether it adds or removes the line break at its end, which no line shows. */
export type PermissionAction =
  | { kind: "command"; command: Clipped<string>; lineCount: number; workdir: string | null }
  | { kind: "diff"; path: string; wholeFile: boolean; lines: Clipped<DiffLine[]>; lineCount: number; finalLineBreak: keyof typeof FINAL_LINE_BREAK | null }

function finalLineBreak(oldText: string | null, newText: string): keyof typeof FINAL_LINE_BREAK | null {
  if (!oldText || !newText || oldText.endsWith("\n") === newText.endsWith("\n")) return null
  return newText.endsWith("\n") ? "added" : "removed"
}

/** The action `input` names, the keys of `input` it shows, whether a sheet
 * shows it in full view, and the command it runs, whole. */
function actionOf(input: Record<string, unknown>): { action: PermissionAction; shown: string[]; readable: boolean; command: string | null } | null {
  const command = commandOf(input)
  const workdir = typeof input.workdir === "string" && safePreview(input.workdir) ? input.workdir : null
  if (command !== null && safeBlock(command) && (input.workdir === undefined || workdir !== null)) {
    const clipped = clipText(command, 1)
    return {
      action: { kind: "command", command: clipped, lineCount: lineCountOf(clipped), workdir },
      shown: workdir === null ? ["command"] : ["command", "workdir"],
      readable: readable(command),
      command,
    }
  }
  const diff = inputDiff(input)
  if (diff === null || !safePreview(diff.path) || !safeBlock(diff.newText) || !safeBlock(diff.oldText ?? "")) return null
  const lines = clipLines(lineDiff(diff.oldText ?? "", diff.newText), 1)
  return {
    action: {
      kind: "diff",
      path: diff.path,
      wholeFile: diff.oldText === null,
      lines,
      lineCount: lines.shown.length + lines.hidden,
      finalLineBreak: finalLineBreak(diff.oldText, diff.newText),
    },
    shown: [typeof input.filePath === "string" ? "filePath" : "path", ...(diff.oldText === null ? ["content"] : ["oldString", "newString"])],
    readable: true,
    command: null,
  }
}

/** The server's words about the call, its scopes and any cautions, or null
 * when it sent something a text sheet cannot show. */
function notesOf(content: PermissionAsk["toolCall"]["content"]): string | null {
  const texts = (content ?? [])
    .filter((item) => previewPart(item) === null)
    .map((item) => (item.type === "content" && item.content.type === "text" && safeBlock(item.content.text) ? item.content.text : null))
  return texts.every((text) => text !== null) ? texts.join("\n\n") : null
}

/** What a desktop call's prompt shows of it: the screen around its target as a base64 PNG, and
 * the keys it presses, spelled out. */
export interface PermissionPreview {
  image: string | null
  keys: string | null
}

type ContentItem = NonNullable<PermissionAsk["toolCall"]["content"]>[number]

/** The part of a desktop call's preview `item` carries, or null for any other item. */
function previewPart(item: ContentItem): Partial<PermissionPreview> | null {
  if (item.type !== "content") return null
  const block = item.content
  if (block.type === "image") return block.mimeType === PREVIEW_MIME ? { image: block.data } : null
  if (block.type !== "text" || !block.text.startsWith(KEYS_HEADING) || !safeBlock(block.text)) return null
  const fenced = block.text.slice(KEYS_HEADING.length).split("\n")
  return fenced.length < 3 ? null : { keys: fenced.slice(1, -1).join("\n") }
}

function previewOf(content: PermissionAsk["toolCall"]["content"]): PermissionPreview | null {
  const parts = (content ?? []).map(previewPart).filter((part) => part !== null)
  return parts.length === 0 ? null : parts.reduce<PermissionPreview>((preview, part) => ({ ...preview, ...part }), { image: null, keys: null })
}

/** The scopes the server's note lists, where the note is that list and nothing else. */
function scopeList(notes: string): string[] | null {
  if (!notes.startsWith(SCOPES_HEADING)) return null
  const listed = notes.slice(SCOPES_HEADING.length)
  let scopes: unknown
  try {
    scopes = JSON.parse(listed)
  } catch {
    return null
  }
  return Array.isArray(scopes) && scopes.every((scope) => typeof scope === "string") && JSON.stringify(scopes, null, 2) === listed ? scopes : null
}

function utf8Length(text: string): number {
  let bytes = 0
  for (const char of text) {
    const code = char.codePointAt(0)!
    bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4
  }
  return bytes
}

/** The command and working directory of a shell scope, which counts its
 * working directory in UTF-8 bytes, or the scope itself for any other. */
function scopeParts(scope: string): { command: string; workdir: string | null } {
  const frame = scope.lastIndexOf(SCOPE_FRAME)
  const length = frame === -1 ? null : FRAME_LENGTH.exec(scope.slice(frame + SCOPE_FRAME.length))
  if (length === null) return { command: scope, workdir: null }
  const bytes = Number(length[1])
  const payload = scope.slice(0, frame)
  const marker = `${SCOPE_WORKDIR}${length[1]}]=`
  for (let at = payload.lastIndexOf(marker); at !== -1; at = at === 0 ? -1 : payload.lastIndexOf(marker, at - 1)) {
    const size = utf8Length(payload.slice(at + marker.length))
    if (size === bytes) return { command: payload.slice(0, at), workdir: payload.slice(at + marker.length) }
    if (size > bytes) break
  }
  return { command: scope, workdir: null }
}

/** A call given as its input's JSON and its raw scopes, as a card shows it. */
export interface CallText {
  command: string | null
  workdir: string | null
  /** The input `command` and `workdir` leave out, or all of it as sent where there is no command to show. */
  input: string | null
  /** The scopes that say more than `command` and `workdir` do. */
  scopes: string[]
}

export function callText(input: string, scopes: string[]): CallText {
  const raw = { command: null, workdir: null, input, scopes }
  let parsed: unknown
  try {
    parsed = JSON.parse(input)
  } catch {
    return raw
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return raw
  const { command, workdir, ...rest } = parsed as Record<string, unknown>
  const parts = scopes.map(scopeParts)
  const named = [workdir, ...parts.map((part) => part.workdir)].filter((dir) => dir != null)
  if (typeof command !== "string" || !safeBlock(command) || !readable(command) || !named.every((dir) => typeof dir === "string" && safePreview(dir)) || !safePreview(rest)) return raw
  const shared = (named[0] as string | undefined) ?? null
  const elsewhere = (dir: string | null) => dir !== null && dir !== shared
  return {
    command,
    workdir: shared,
    input: Object.keys(rest).length > 0 ? JSON.stringify(rest, null, 2) : null,
    scopes: parts.filter((part) => part.command !== command || elsewhere(part.workdir)).map((part) => (elsewhere(part.workdir) ? `${part.command}\n${workdirLine(part.workdir!)}` : part.command)),
  }
}

/** What a sheet that cut a block short says about the rest. */
export function cutNote(hidden: number, uncounted: boolean): string {
  if (uncounted) return hidden > 0 ? `And more than ${hidden} lines.` : "And more lines."
  return `And ${hidden} more ${hidden === 1 ? "line" : "lines"}.`
}

/** Everything a permission sheet without the web's views must show before
 * offering a grant, and whether it shows all of it in full view: what the
 * call does, the rest of its input, the targets it reaches, and the server's
 * notes. A note that only lists scopes shows as the scopes no target shows.
 * A working directory every command shares shows once, under the action, and
 * a target that repeats the action word for word does not show again.
 * Whether the sheet may allow the call is decided on every target and scope
 * as the server sent them. */
export function permissionReview({ toolCall, replaced, options }: PermissionAsk) {
  const meta = toolCall._meta?.caudra
  const rows = meta && typeof meta === "object" && "permissionTargets" in meta ? meta.permissionTargets : null
  const read = Array.isArray(rows) ? rows.map(targetOf) : []
  const reached = read.every((target): target is ReadTarget => target !== null) ? read : []
  const permissionTool = meta && typeof meta === "object" && "permissionTool" in meta ? meta.permissionTool : null
  const tool = typeof permissionTool === "string" && permissionTool.trim() && safePreview(permissionTool) ? permissionTool : null
  const serverTitle = toolCall.title && safePreview(toolCall.title) ? toolCall.title : null
  const raw = toolCall.rawInput
  const object = raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, unknown>) : null
  const found = object && actionOf(object)
  const rest = object && Object.fromEntries(Object.entries(object).filter(([key]) => !found?.shown.includes(key)))
  const restShown = rest !== null && safePreview(rest)
  const input = rest && restShown && Object.keys(rest).length > 0 ? clipText(JSON.stringify(rest, null, 2), 1) : null
  const action = found?.action ?? null
  const notes = notesOf(toolCall.content)
  const listed = notes === null ? null : scopeList(notes)
  const unshown = (listed ?? [])
    .map(scopeParts)
    .filter(({ command, workdir }) => !reached.some((target) => target.value === command && target.workdir === workdir))
  const scopes: PermissionScope[] = unshown.map(({ command, workdir }) => {
    const scope = clipText(command, 1)
    return { scope, lineCount: lineCountOf(scope), workdir }
  })
  const clippedNotes = notes && listed === null ? clipText(notes, 1) : null
  const complete =
    restShown &&
    (action !== null || input !== null) &&
    notes !== null &&
    reached.every(({ shown, value }) => uncut(shown.target) && readable(value)) &&
    unshown.every(({ command, workdir }) => safeBlock(command) && readable(command) && (workdir === null || safePreview(workdir))) &&
    scopes.every(({ scope }) => uncut(scope)) &&
    uncut(input) &&
    uncut(clippedNotes) &&
    found?.readable !== false &&
    uncut(action?.kind === "command" ? action.command : (action?.lines ?? null))
  const faithful = !replaced && tool !== null && serverTitle !== null && reached.length > 0 && complete && options.every((o) => safePreview(o.name))
  const shared = sharedWorkdir(action, reached, unshown)
  const shownAction = action?.kind === "command" && shared !== null ? { ...action, workdir: shared } : action
  const actionWorkdir = shownAction?.kind === "command" ? shownAction.workdir : null
  const shownTargets = reached.filter((target) => !repeatsAction(target, found?.command ?? null, actionWorkdir))
  const targets = shownTargets.map((target) => shownTarget(target, shared))
  const shownCommands = shownTargets.filter(({ kind }) => kind === "command").length
  const title = titleOf(tool, serverTitle, question(reached, shownCommands))
  const shownScopes = scopes.map((scope) => (scope.workdir !== null && scope.workdir === shared ? { ...scope, workdir: null } : scope))
  return { faithful, title, place: permissionPlace(toolCall), targets, action: shownAction, input, notes: clippedNotes, scopes: shownScopes, preview: previewOf(toolCall.content) }
}

/** A title a person reads at a glance, as the TUI's permission prompt words
 * it for Caudra's own tools. Any other tool keeps its name, with the server's
 * title for the call. */
function titleOf(tool: string | null, serverTitle: string | null, asked: string | null): string {
  if (tool === null) return serverTitle ?? UNTITLED_ASK
  if (ownTool(tool)) return asked ?? `Allow ${tool}?`
  return serverTitle === null ? `Allow ${tool}?` : `${tool}: ${serverTitle}`
}

export function rejects(kind: PermissionOptionKind): boolean {
  return REJECTS.has(kind)
}

/** The options a permission ask offers: all of them, or only the rejections
 * where it stands in for a call too long to show. */
export function shownOptions(ask: PermissionAsk): PermissionOption[] {
  return ask.replaced ? ask.options.filter((option) => rejects(option.kind)) : ask.options
}

/** What the seat offers the ask it shows. */
export interface AskSeat {
  sessionId: string
  /** Shows the next question put off, or null where no other waits. */
  next: (() => void) | null
  /** Hides every question put off until the person opens them again. */
  putAside: () => void
}

/** One keyed action of the footer: its button's words, its tooltip, and the
 * word the hint row gives its key. */
export interface FooterAction {
  label: string
  tip: string
  hint: string
  run: () => void
}

/** Later on the agent's own question it waits on; Next on one put off, where another waits. */
export function laterAction(ask: QuestionAsk, answer: Answer, seat: AskSeat): FooterAction | null {
  if (ask.replaced || ask.source !== null) return null
  if (isDeferred(ask)) return seat.next && { label: NEXT, tip: TIP_NEXT, hint: NEXT_HINT, run: seat.next }
  if (ask.delivery?.kind !== "deferrable") return null
  return { label: LATER, tip: TIP_LATER, hint: LATER_HINT, run: () => answer(ask.requestId, DEFERRED_ANSWER) }
}

/** Dismiss sends the note along; a question put off is put aside instead, as nothing waits on it. */
export function dismissAction(ask: QuestionAsk, answer: Answer, seat: AskSeat, note: string): FooterAction {
  if (isDeferred(ask)) return { label: PUT_ASIDE, tip: TIP_PUT_ASIDE, hint: PUT_ASIDE_HINT, run: seat.putAside }
  return { label: DISMISS, tip: TIP_DISMISS, hint: DISMISS_HINT, run: () => answer(ask.requestId, questionReply(null, note)) }
}

/** Opens the side question panel about `ask`'s form, where the session takes one. */
export function useAskAbout(sessionId: string, ask: Ask): (() => void) | null {
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_CLARIFY_FEATURE))
  const tasks = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const context = offered ? clarification(ask) : null
  if (context === null) return null
  const taskId = tasks ? clarifiedTask(ask) : undefined
  const questions = suggestable(ask)
  return () =>
    setBtwOpen(sessionId, { requestId: ask.requestId, context, ...(taskId !== undefined && { taskId }), ...(questions !== null && { questions }) })
}

/** Stops what asked `ask`, while it works: the child that asked, or else the
 * session's run. Its note goes to the composer. */
export function useStopFromAsk(sessionId: string, ask: Ask): (() => void) | null {
  const asker = askingChild(ask)
  const working = useApp((state) => {
    const session = state.sessions[sessionId]
    if (asker === null) return session?.turn != null
    return session?.readiness === "ready" && session.subagents.some((row) => row.id === asker && row.state === "working" && !row.stopping)
  })
  const stopFromAsk = useApp((state) => state.stopFromAsk)
  return working ? () => stopFromAsk(sessionId, ask.requestId, asker) : null
}
