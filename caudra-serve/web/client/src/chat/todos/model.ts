import type { z } from "zod"

import type { BatchEntry, todoItemSchema, ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { BATCH_TOOL } from "@/chat/child-calls"
import { earlierThan } from "@/chat/children/reconcile"
import type { Turn } from "@/chat/turns"
import type { ChatItem, ChatSession, ToolCallState, Transcript } from "@/chat/types"

export type TodoStatus = z.infer<typeof todoItemSchema>["status"]
/** One step of the model's list, from a `todo_write` call or a plain ACP plan. */
export interface Todo {
  content: string
  status: TodoStatus
}

/** How many rows the panel shows before it scrolls. */
export const MAX_VISIBLE_TODOS = 8
export const NO_TODOS: readonly Todo[] = []
export const TODOS = "Todos"
export const HIDE_TODOS = "Hide todos"
export const SHOW_TODOS = "Show todos"
export const TOGGLE_TODOS = "Show or hide the todo list"
export const TASK_LABEL = "Task:"
export const TODO_TOOL = "todo_write"
export const TODO_STATUS_LABELS: Record<TodoStatus, string> = {
  completed: "Done",
  in_progress: "In progress",
  pending: "To do",
  cancelled: "Cancelled",
}
const TODOS_TARGET = "todos"
const SEPARATOR = " · "

/** Each turn's calls that may write the list, by the turn they were read from. */
const writers = new WeakMap<Turn, readonly string[]>()

/** A call that may write the list: a `todo_write`, a batch that may run one, or one not named yet. */
function mayWrite(item: ChatItem | undefined): boolean {
  if (item?.type !== "tool") return false
  const { toolName } = item.call
  return toolName === null || toolName === TODO_TOOL || toolName === BATCH_TOOL
}

/** The list a batch child set, once it succeeded. Its output passed the schema as a nested ToolOutput. */
function entryList(entry: BatchEntry | undefined): readonly Todo[] | null {
  if (entry?.status !== "Success") return null
  const nested = entry.output as ToolOutput | undefined
  return nested !== undefined && "TodoList" in nested ? nested.TodoList : null
}

/** The list a call wrote, or, for a batch, the last list its children set. */
function outputList({ structured }: ToolCallState): readonly Todo[] | null {
  const output = structured?.output
  if (output === undefined) return null
  if ("TodoList" in output) return output.TodoList
  if (!("Batch" in output)) return null
  const { entries } = output.Batch
  for (let index = entries.length - 1; index >= 0; index--) {
    const list = entryList(entries[index])
    if (list !== null) return list
  }
  return null
}

function draftedList({ structured }: ToolCallState): readonly Todo[] | null {
  const preview = structured?.preview
  return preview === undefined || "deferred" in preview ? null : preview.todos
}

/** The list a call wrote, or the part of it the model has written so far. */
function writtenTodos(call: ToolCallState): readonly Todo[] | null {
  return outputList(call) ?? draftedList(call)
}

/** The list `item` set: its output, else the list the model is still writing,
 * unless the call failed, was stopped, ended without one, or the response left it behind. */
function listOf(item: ChatItem | undefined): readonly Todo[] | null {
  if (item?.type !== "tool") return null
  const { call } = item
  const output = outputList(call)
  if (output !== null) return output
  const writing = isOpen(call.execution) && call.execution !== "cancelling" && call.provenance !== "abandoned"
  return writing ? draftedList(call) : null
}

function latestOf(keys: readonly string[], entities: Transcript["entities"]): readonly Todo[] | null {
  for (let index = keys.length - 1; index >= 0; index--) {
    const list = listOf(entities[keys[index]])
    if (list !== null) return list
  }
  return null
}

function writersOf(turn: Turn, entities: Transcript["entities"]): readonly string[] {
  let keys = writers.get(turn)
  if (keys === undefined) {
    keys = turn.items.filter((key) => mayWrite(entities[key]))
    writers.set(turn, keys)
  }
  return keys
}

/** The list the latest `todo_write` of `transcript` set, or null where none
 * did. A turn's calls are looked up once per turn, so a frame that streams
 * text reads only the calls that may write the list. */
export function currentTodos(transcript: Pick<Transcript, "entities" | "turns">): readonly Todo[] | null {
  const { entities, turns } = transcript
  for (let index = turns.order.length - 1; index >= 0; index--) {
    const list = latestOf(writersOf(turns.byId[turns.order[index]], entities), entities)
    if (list !== null) return list
  }
  return null
}

/** The list of the child `subagentId`, from its own conversation. */
function childTodos(session: ChatSession, subagentId: string): readonly Todo[] | null {
  const conversation = session.childConversations[subagentId]
  return conversation === undefined ? null : currentTodos(conversation.shown)
}

/** Where no page the child `subagentId` holds has a list but earlier pages
 * may: the first message the held pages show, which the child's open view
 * reads back from. Null otherwise, and while a read is out. */
export function todosBefore(session: ChatSession | undefined, subagentId: string): number | null {
  if (session === undefined || childTodos(session, subagentId) !== null) return null
  const conversation = session.childConversations[subagentId]
  return conversation === undefined || conversation.history.reading !== null ? null : earlierThan(conversation)
}

/** The list shown for `session`, or for its child `subagentId`. A session
 * without any `todo_write`, as a plain ACP agent's, shows its plan. */
export function todosOf(session: ChatSession | undefined, subagentId: string | null): readonly Todo[] {
  if (session === undefined) return NO_TODOS
  const list = subagentId === null ? (currentTodos(session) ?? session.plan) : childTodos(session, subagentId)
  return list === null || list.length === 0 ? NO_TODOS : list
}

/** Whether the conversation in view, `session` or its open child `shownChild`, has a list to show. */
export function hasTodos(session: ChatSession | undefined, shownChild: string | null): boolean {
  return todosOf(session, shownChild).length > 0
}

export function doneCount(items: readonly Todo[]): number {
  return items.filter((todo) => todo.status === "completed").length
}

export function progressText(items: readonly Todo[]): string {
  return `${doneCount(items)}/${items.length}`
}

/** What a `todo_write` row names after its verb: the list, and how far along it is. */
export function todoTarget(call: ToolCallState): string {
  const items = writtenTodos(call)
  return items === null || items.length === 0 ? TODOS_TARGET : `${TODOS_TARGET}${SEPARATOR}${progressText(items)}`
}

/** The name a child's list goes by, as the terminal UI shows it. */
export function taskTitle(task: string): string {
  return `${TASK_LABEL} ${task}`
}

/** The panel's heading: the list, the task a child's list belongs to, and how far along it is. */
export function panelTitle(items: readonly Todo[], task: string | null): string {
  return [TODOS, ...(task === null ? [] : [taskTitle(task)]), progressText(items)].join(SEPARATOR)
}

/** What the chip says on hover: the step in progress, else how many are done. */
export function todoTip(items: readonly Todo[], task: string | null): string {
  const working = items.find((todo) => todo.status === "in_progress")
  const text = working === undefined ? `${doneCount(items)} of ${items.length} todo items done` : working.content
  return task === null ? text : `${taskTitle(task)}\n${text}`
}

/** The step in progress, else the next one to do, null once nothing is left
 * to do. A session's status names the same one as its `focus`. */
export function focusOf(items: readonly Pick<Todo, "status">[]): number | null {
  const working = items.findIndex((todo) => todo.status === "in_progress")
  if (working >= 0) return working
  const next = items.findIndex((todo) => todo.status === "pending")
  return next >= 0 ? next : null
}

/** The row the reader watches: the step in focus, else the first. */
export function focusIndex(items: readonly Todo[]): number {
  return focusOf(items) ?? 0
}

/** The first row shown so that the focused one sits mid-panel, as far as the list allows. */
export function firstShown(items: readonly Todo[], visible = MAX_VISIBLE_TODOS): number {
  return Math.min(Math.max(0, focusIndex(items) - Math.floor(visible / 2)), Math.max(0, items.length - visible))
}
