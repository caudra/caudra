import type { PermissionOption, PermissionOptionKind } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import { DEFERRED_ANSWER, questionReply } from "@/acp/controls"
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
import { clipLines, clipText, type Clipped } from "@/chat/budget"
import { askingChild } from "@/chat/children/session"
import { lineDiff, type DiffLine } from "@/chat/diff"
import { isDeferred, type QuestionAsk } from "@/chat/question"
import { commandOf, inputDiff } from "@/chat/tools/model"
import type { Ask, RequestId } from "@/chat/types"
import { useApp } from "@/store"

export type Answer = (requestId: RequestId, answer: AskAnswer) => void
export type PermissionAsk = Extract<Ask, { kind: "permission" }>

export const UNTITLED_ASK = "Allow this tool call?"
const REJECTS: ReadonlySet<PermissionOptionKind> = new Set(["reject_once", "reject_always"])
const UNSAFE_PREVIEW = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u
const UNSAFE_BLOCK = /[\0-\x08\x0b-\x1f\x7f-\x9f\p{Cf}\p{Zl}\p{Zp}]/u
const ACCESS = new Set(["read", "list", "write", "execute", "search", "connect"])
const TARGET_KIND = new Set(["file", "directory", "url", "command", "query"])

export function safePreview(value: unknown): boolean {
  if (typeof value === "string") return !UNSAFE_PREVIEW.test(value)
  return !value || typeof value !== "object" || Object.entries(value).every(([key, item]) => safePreview(key) && safePreview(item))
}

/** One target the call reaches: how and what kind, with its attributes, then
 * the target itself, which a command may spread over lines. */
export interface PermissionTarget {
  heading: string
  target: Clipped<string>
}

function targetOf(value: unknown): PermissionTarget | null {
  if (!value || typeof value !== "object") return null
  const { target, ...row } = value as Record<string, unknown>
  if (!safePreview(row) || typeof row.access !== "string" || !ACCESS.has(row.access) || typeof row.kind !== "string" || !TARGET_KIND.has(row.kind)) return null
  if (typeof target !== "string" || !target.trim() || !(row.kind === "command" ? safeBlock(target) : safePreview(target))) return null
  if (row.attributes != null && (typeof row.attributes !== "object" || Array.isArray(row.attributes) || !Object.values(row.attributes).every((a) => typeof a === "string"))) return null
  return { heading: `${row.access} ${row.kind}${row.attributes ? ` ${JSON.stringify(row.attributes)}` : ""}`, target: clipText(target, 1) }
}

/** Whether `text` reads as it is in a block that keeps its line breaks and tabs. */
function safeBlock(text: string): boolean {
  return !UNSAFE_BLOCK.test(text)
}

function uncut(clipped: { hidden: number; uncounted: boolean } | null): boolean {
  return clipped === null || (clipped.hidden === 0 && !clipped.uncounted)
}

/** What the call would do, in the form a small screen shows best: a shell
 * command with its working directory, or the change a file tool would make. */
export type PermissionAction =
  | { kind: "command"; command: Clipped<string>; workdir: string | null }
  | { kind: "diff"; path: string; wholeFile: boolean; lines: Clipped<DiffLine[]> }

/** The action `input` names, and the keys of `input` it shows. */
function actionOf(input: Record<string, unknown>): { action: PermissionAction; shown: string[] } | null {
  const command = commandOf(input)
  const workdir = typeof input.workdir === "string" && safePreview(input.workdir) ? input.workdir : null
  if (command !== null && safeBlock(command) && (input.workdir === undefined || workdir !== null)) {
    return { action: { kind: "command", command: clipText(command, 1), workdir }, shown: workdir === null ? ["command"] : ["command", "workdir"] }
  }
  const diff = inputDiff(input)
  if (diff === null || !safePreview(diff.path) || !safeBlock(diff.newText) || !safeBlock(diff.oldText ?? "")) return null
  const lines = clipLines(lineDiff(diff.oldText ?? "", diff.newText), 1)
  return {
    action: { kind: "diff", path: diff.path, wholeFile: diff.oldText === null, lines },
    shown: [typeof input.filePath === "string" ? "filePath" : "path", ...(diff.oldText === null ? ["content"] : ["oldString", "newString"])],
  }
}

/** The server's words about the call, its scopes and any cautions, or null
 * when it sent something a text sheet cannot show. */
function notesOf(content: PermissionAsk["toolCall"]["content"]): string | null {
  const texts = (content ?? []).map((item) => (item.type === "content" && item.content.type === "text" && safeBlock(item.content.text) ? item.content.text : null))
  return texts.every((text) => text !== null) ? texts.join("\n\n") : null
}

/** What a sheet that cut a block short says about the rest. */
export function cutNote(hidden: number, uncounted: boolean): string {
  if (uncounted) return hidden > 0 ? `And more than ${hidden} lines.` : "And more lines."
  return `And ${hidden} more ${hidden === 1 ? "line" : "lines"}.`
}

/** Everything a permission sheet without the web's views must show before
 * offering a grant, and whether it shows all of it: what the call does, the
 * rest of its input, the targets it reaches, and the server's notes. */
export function permissionReview({ toolCall, replaced, options }: PermissionAsk) {
  const meta = toolCall._meta?.caudra
  const rows = meta && typeof meta === "object" && "permissionTargets" in meta ? meta.permissionTargets : null
  const read = Array.isArray(rows) ? rows.map(targetOf) : []
  const targets = read.every((target): target is PermissionTarget => target !== null) ? read : []
  const tool = meta && typeof meta === "object" && "permissionTool" in meta ? meta.permissionTool : null
  const title = typeof tool === "string" && tool.trim() && safePreview(tool) && toolCall.title && safePreview(toolCall.title) ? `${tool}: ${toolCall.title}` : ""
  const raw = toolCall.rawInput
  const object = raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, unknown>) : null
  const found = object && actionOf(object)
  const rest = object && Object.fromEntries(Object.entries(object).filter(([key]) => !found?.shown.includes(key)))
  const restShown = rest !== null && safePreview(rest)
  const input = rest && restShown && Object.keys(rest).length > 0 ? clipText(JSON.stringify(rest, null, 2), 1) : null
  const action = found?.action ?? null
  const notes = notesOf(toolCall.content)
  const clippedNotes = notes ? clipText(notes, 1) : null
  const complete =
    restShown &&
    (action !== null || input !== null) &&
    notes !== null &&
    targets.every(({ target }) => uncut(target)) &&
    uncut(input) &&
    uncut(clippedNotes) &&
    uncut(action?.kind === "command" ? action.command : (action?.lines ?? null))
  const faithful = !replaced && !!title && targets.length > 0 && complete && options.every((o) => safePreview(o.name))
  return { faithful, title, targets, action, input, notes: clippedNotes }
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
