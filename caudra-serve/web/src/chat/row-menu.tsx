import { CopyIcon, ExternalLinkIcon, FolderOpenIcon, GitForkIcon, PencilIcon, RotateCcwIcon, TextQuoteIcon, Undo2Icon } from "lucide-react"
import { useContext, useState, type ComponentProps } from "react"
import { toast } from "sonner"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE, type RevertAnchor } from "@/acp/controls"
import { CenterContext } from "#web/center/context"
import { cut } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import { useDelegated } from "#web/chat/children/source"
import { cite } from "#web/chat/cite"
import { CITE_KEYS, CITE_LABEL, CITE_PROMPT, CITE_REPLY } from "#web/chat/cite-source"
import { PlaceLink } from "#web/chat/file-link"
import { RowDetails } from "#web/chat/row-details"
import { REVIEW_PASSAGES } from "@/chat/review"
import { ReviewPanel } from "#web/chat/review-panel"
import { reviewSources } from "#web/chat/review-sources"
import { splitChildSession } from "@/chat/children/session"
import { placeOf } from "#web/chat/tools/bodies/registry"
import { copyValue, shownCommand, toolOutputText } from "@/chat/tools/model"
import { ServicesContext, TranscriptContext, useItem } from "@/chat/transcript"
import { turnFacts } from "@/chat/turn/facts"
import { lastPrompt } from "@/chat/turns"
import type { MessageItem, ToolItem } from "@/chat/types"
import { DropdownMenuItem, DropdownMenuSeparator, DropdownMenuShortcut } from "#web/components/ui/dropdown-menu"
import { EditPromptDialog, idle, RevertRowDialog, usePromptRetry } from "#web/composer/prompt-actions"
import { UNDO_REVERT_LABEL } from "#web/controls/model"
import { copy } from "#web/lib/clipboard"
import { MESSAGE_ID_PATTERN, messageCreatedAt } from "@/lib/typeid"
import { TaskLink } from "#web/orchestration/task-link"
import { actionFailed } from "#web/sessions/session-row"
import { chatOpenFor, controlsOf, sessionFeatures, StoreContext, useApp } from "@/store"

const TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" })
const PROMPT_EXCERPT_CHARS = 60
const NESTED_NOTE = "Fork and revert work from the main chat."
const ACTION_LABELS = {
  copy: "Copy", copyCommand: "Copy command", copyInput: "Copy input", copyOutput: "Copy output",
  cite: CITE_LABEL, edit: "Edit", retry: "Retry", forkBefore: "Fork before this prompt", fork: "Fork here",
  revert: "Revert…", undo: UNDO_REVERT_LABEL, review: REVIEW_PASSAGES,
} as const
const COPY_NOUNS = { user: "Prompt", agent: "Response", thought: "Thinking" } as const

type RowItem = MessageItem | ToolItem
type Dialog = "edit" | "revert" | "review" | null
type RowAction = keyof typeof ACTION_LABELS
type CopyAction = Extract<RowAction, "copy" | "copyCommand" | "copyInput" | "copyOutput">

export function rowAnchor(item: RowItem): RevertAnchor | null {
  if (item.type === "tool") return item.id && !isOpen(item.call.execution) && item.call.execution !== "unknown" ? { toolCallId: item.id } : null
  if (item.local === "pending") return null
  const match = /^(user|agent|thought):([^:]+)(?::thought:(\d+))?$/.exec(item.key)
  if (!match || !MESSAGE_ID_PATTERN.test(match[2])) return null
  const [, role, messageId, part] = match
  if (role === "thought") return part !== undefined && Number.isSafeInteger(Number(part)) ? { messageId, role, part: Number(part) } : null
  return part === undefined ? { messageId, role: role as "user" | "agent" } : null
}

function rowActions(item: RowItem, options: { features: readonly string[]; ready: boolean; canFork: boolean; last: boolean; nested: boolean; pending: boolean }): RowAction[] {
  const { features, ready, canFork, last, nested, pending } = options
  if (nested) return []
  const actions: RowAction[] = item.type === "message" && item.role !== "thought" && item.text !== "" ? ["cite"] : []
  if (ready && pending && features.includes(REVERT_AT_FEATURE) && features.includes(UNREVERT_FEATURE)) actions.push("undo")
  if (rowAnchor(item) === null) return actions
  const prompt = item.type === "message" && item.role === "user"
  if (ready && prompt && features.includes(REWIND_FEATURE)) actions.push("edit")
  if (ready && prompt && last && features.includes(RETRY_FEATURE)) actions.push("retry")
  if (canFork && features.includes(FORK_FEATURE) && (prompt || features.includes(REVERT_AT_FEATURE))) actions.push(prompt ? "forkBefore" : "fork")
  if (ready && features.includes(REVERT_AT_FEATURE) && features.includes(REVERT_FEATURE)) actions.push("revert")
  return actions
}

export function CopyMenuItem({ text, kind = "copy", noun }: { text: string; kind?: CopyAction; noun: string }) {
  return text === "" ? null : <DropdownMenuItem onSelect={() => void copy(text, noun, true)}><CopyIcon />{ACTION_LABELS[kind]}</DropdownMenuItem>
}

function CopyItems({ item }: { item: RowItem }) {
  if (item.type === "message") return <CopyMenuItem text={item.text} noun={COPY_NOUNS[item.role]} />
  const { call } = item
  const command = call.toolName === "shell" ? shownCommand(call) : null
  return <>
    <CopyMenuItem kind={command !== null ? "copyCommand" : "copyInput"} noun={command !== null ? "Command" : "Input"} text={copyValue(command ?? call.rawInput)} />
    <CopyMenuItem kind="copyOutput" noun="Output" text={toolOutputText(call)} />
  </>
}

function ToolLinks({ item }: { item: ToolItem }) {
  const delegated = useDelegated(item, useContext(ServicesContext).sessionId)
  const output = item.call.structured?.output
  const place = output && !("deferred" in output) ? placeOf(output) : null
  const input = item.call.rawInput
  const file = item.call.toolName?.startsWith("file_") && typeof input === "object" && input !== null && "filePath" in input && typeof input.filePath === "string" ? input.filePath : null
  const task = output && "Tasks" in output ? output.Tasks : null
  return <>
    {delegated && <DropdownMenuItem asChild><TaskLink taskId={delegated}><ExternalLinkIcon />Open subagent</TaskLink></DropdownMenuItem>}
    {file ? (
      <DropdownMenuItem asChild><PlaceLink place={{ file }} className=""><FolderOpenIcon />Open in workbench</PlaceLink></DropdownMenuItem>
    ) : place && (
      <DropdownMenuItem asChild><PlaceLink place={place} className=""><ExternalLinkIcon />Open full output</PlaceLink></DropdownMenuItem>
    )}
    {!delegated && task?.map((entry) => <DropdownMenuItem key={entry.task_id} asChild><TaskLink taskId={entry.task_id}><ExternalLinkIcon />Open subagent{task.length > 1 ? ` · ${entry.label}` : ""}</TaskLink></DropdownMenuItem>)}
  </>
}

function Actions({ item, sessionId, nested, dialog }: { item: RowItem; sessionId: string; nested: boolean; dialog: (dialog: Dialog) => void }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => idle(state, sessionId))
  const prompt = item.type === "message" && item.role === "user"
  const canFork = useApp((state) => {
    const session = state.sessions[sessionId]
    return chatOpenFor(state, sessionId) && session?.readiness === "ready" && !session.turn?.stopping && (prompt || idle(state, sessionId))
  })
  const last = useApp((state) => state.sessions[sessionId] !== undefined && lastPrompt(state.sessions[sessionId].turns) === item.key)
  const pending = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const fork = useApp((state) => state.forkSession)
  const unrevert = useApp((state) => state.unrevert)
  const addContext = useApp((state) => state.addContext)
  const flat = useContext(CenterContext)?.flat ?? false
  const retry = usePromptRetry(sessionId, item.key)
  const actions = rowActions(item, { features, ready, canFork, last, nested, pending })
  const anchor = rowAnchor(item)
  const forkAt = anchor && (features.includes(REVERT_AT_FEATURE) ? anchor : "messageId" in anchor ? anchor.messageId : null)
  return <>
    <CopyItems item={item} />
    <DropdownMenuItem onSelect={() => dialog("review")}><TextQuoteIcon />{ACTION_LABELS.review}</DropdownMenuItem>
    {actions.includes("cite") && item.type === "message" && (
      <DropdownMenuItem onSelect={() => cite(addContext, sessionId, { label: prompt ? CITE_PROMPT : CITE_REPLY, text: item.text, source: { kind: "selection" } })}>
        <TextQuoteIcon />{ACTION_LABELS.cite}<DropdownMenuShortcut>{CITE_KEYS}</DropdownMenuShortcut>
      </DropdownMenuItem>
    )}
    {!nested && item.type === "tool" && <ToolLinks item={item} />}
    {actions.some((action) => action !== "cite") && <DropdownMenuSeparator />}
    {actions.includes("edit") && <DropdownMenuItem onSelect={() => dialog("edit")}><PencilIcon />{ACTION_LABELS.edit}</DropdownMenuItem>}
    {actions.includes("retry") && <DropdownMenuItem onSelect={() => void retry.retry()}><RotateCcwIcon />{ACTION_LABELS.retry}</DropdownMenuItem>}
    {forkAt && (actions.includes("forkBefore") || actions.includes("fork")) && (
      <DropdownMenuItem onSelect={() => void fork(sessionId, forkAt, flat ? "tab" : undefined).catch(actionFailed)}><GitForkIcon />{ACTION_LABELS[prompt ? "forkBefore" : "fork"]}</DropdownMenuItem>
    )}
    {actions.includes("revert") && <DropdownMenuItem onSelect={() => dialog("revert")}><Undo2Icon />{ACTION_LABELS.revert}</DropdownMenuItem>}
    {actions.includes("undo") && <DropdownMenuItem onSelect={() => void unrevert(sessionId).then((text) => toast.success(text)).catch(actionFailed)}><RotateCcwIcon />{ACTION_LABELS.undo}</DropdownMenuItem>}
  </>
}

function RowContents({ rowKey, nested, dialog }: { rowKey: string; nested: boolean; dialog: (dialog: Dialog) => void }) {
  const item = useItem(rowKey)
  const store = useContext(StoreContext)
  const { sessionId } = useContext(ServicesContext)
  if (item?.type !== "message" && item?.type !== "tool") return null
  return store && sessionId ? <Actions item={item} sessionId={sessionId} nested={nested} dialog={dialog} /> : <CopyItems item={item} />
}

export function ChatRowMenu({ rowKey, nested = false, ...props }: ComponentProps<typeof RowDetails> & { rowKey: string; nested?: boolean }) {
  const { sessionId, rootSessionId, childConversation } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const store = useContext(StoreContext)
  const [dialog, setDialog] = useState<Dialog>(null)
  const item = transcript.get().entities[rowKey]
  const at = item?.type === "message" || item?.type === "tool" ? rowAnchor(item) : null
  const child = nested || childConversation === true || !!sessionId?.includes("/") || (item?.type === "tool" && item.call.subagentId !== null)
  const created = at && "messageId" in at ? messageCreatedAt(at.messageId) : null
  const sent = rowKey.startsWith("user:") ? created ?? turnFacts(transcript.get(), rowKey)?.sentAt : null
  const facts = sent != null || created != null ? [...props.facts, { label: sent != null ? "Sent" : "Created", value: TIME.format((sent ?? created)!) }] : props.facts
  const label = item?.type === "message" && item.role === "user" ? `prompt · ${cut(item.text.replace(/\s+/g, " ").trim(), PROMPT_EXCERPT_CHARS)}` : props.label
  return <>
    <RowDetails {...props} label={label} restoreFocus={dialog === null} facts={facts} notes={child ? [...(props.notes ?? []), NESTED_NOTE] : props.notes}><RowContents rowKey={rowKey} nested={child} dialog={setDialog} /></RowDetails>
    {store && sessionId && !child && dialog === "edit" && <EditPromptDialog sessionId={sessionId} messageKey={rowKey} open onOpenChange={(open) => !open && setDialog(null)} />}
    {store && sessionId && !child && at && dialog === "revert" && <RevertRowDialog sessionId={sessionId} at={at} open onOpenChange={(open) => !open && setDialog(null)} />}
    {store && sessionId && dialog === "review" && (item?.type === "message" || item?.type === "tool") && <ReviewPanel sessionId={rootSessionId ?? splitChildSession(sessionId)?.parent ?? sessionId} sources={reviewSources(item, sessionId)} close={() => setDialog(null)} />}
  </>
}
