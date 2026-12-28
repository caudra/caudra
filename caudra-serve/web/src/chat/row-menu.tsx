import { ArrowDownToLineIcon, CopyIcon, ExternalLinkIcon, FolderOpenIcon, GitForkIcon, HighlighterIcon, MessageSquareQuoteIcon, PanelRightOpenIcon, PencilIcon, Redo2Icon, RotateCcwIcon, SquareIcon, TextQuoteIcon, Undo2Icon } from "lucide-react"
import { useContext, useState, type ComponentProps } from "react"
import { toast } from "sonner"

import { CenterContext } from "#web/center/context"
import { useDelegated } from "#web/chat/children/source"
import { cite, quoteElsewhere } from "#web/chat/cite"
import { CITE_KEYS } from "#web/chat/cite-source"
import { CITE_LABEL, CITE_PROMPT, CITE_REPLY, QUOTE_ELSEWHERE } from "@/chat/cite-words"
import { PlaceLink } from "#web/chat/file-link"
import { RowDetails } from "#web/chat/row-details"
import { REVIEW_PASSAGES } from "@/chat/review"
import { ReviewPanel } from "#web/chat/review-panel"
import { reviewSources } from "@/chat/review-sources"
import { BACKGROUND_CHILD } from "@/chat/children/words"
import { splitChildSession } from "@/chat/children/session"
import { OPEN_OUTPUT, opensOutput, shellCall, shellRefusal, STOP_COMMAND, STOP_FOREGROUND_KEEPS } from "@/chat/shell-view"
import { takesShellControl, useShellOf } from "#web/chat/shells/open-shell"
import { useNestingDepth } from "#web/chat/tools/nesting"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { placeOf } from "#web/chat/tools/bodies/registry"
import { callFile, copyValue, shownCommand, toolOutputText } from "@/chat/tools/model"
import { ServicesContext, TranscriptContext, useItem } from "@/chat/transcript"
import { lastPrompt } from "@/chat/turns"
import { COPY_RESPONSE, turnReply } from "@/chat/turn/facts"
import type { ToolItem } from "@/chat/types"
import type { Context } from "@/composer/draft"
import { canFork as forkable, COPY_LABELS, forkPoint, idle, NESTED_NOTE, OPEN_FULL_OUTPUT, OPEN_SUBAGENT, PROMPT_ACTION_LABELS, promptLabel, rowActions, rowAnchor, rowTime, type RowItem } from "@/chat/row-actions"
import type { RowAction } from "#web/components/surfaces/list-card"
import { DropdownMenuItem, DropdownMenuSeparator, DropdownMenuShortcut } from "#web/components/ui/dropdown-menu"
import { MenuActions } from "#web/components/ui/menu-parts"
import { EditPromptDialog, RevertRowDialog, usePromptRetry } from "#web/composer/prompt-actions"
import { copy } from "#web/lib/clipboard"
import { TaskLink } from "#web/orchestration/task-link"
import { actionFailed } from "#web/sessions/session-row"
import { controlsOf, sessionFeatures, StoreContext, useApp } from "@/store"

const ACTION_LABELS = {
  ...COPY_LABELS, cite: CITE_LABEL, ...PROMPT_ACTION_LABELS, review: REVIEW_PASSAGES,
} as const
const COPY_NOUNS = { user: "Prompt", agent: "Response", thought: "Thinking" } as const

type Dialog = "edit" | "revert" | "review" | "stop-shell" | null
type CopyAction = "copy" | "copyCommand" | "copyInput" | "copyOutput"

export function CopyMenuItem({ text, kind = "copy", noun }: { text: string; kind?: CopyAction; noun: string }) {
  return text === "" ? null : <DropdownMenuItem onSelect={() => void copy(text, noun, true)}><CopyIcon />{ACTION_LABELS[kind]}</DropdownMenuItem>
}

function CopyItems({ item }: { item: RowItem }) {
  const source = useContext(TranscriptContext)
  if (item.type === "message" && item.role === "agent") {
    const response = () => turnReply(source.get(), item.key) || item.text
    return <>
      <DropdownMenuItem onSelect={() => void copy(response(), COPY_NOUNS.agent, true)}><CopyIcon />{COPY_RESPONSE}</DropdownMenuItem>
      {response() !== item.text && <DropdownMenuItem onSelect={() => void copy(item.text, "Message", true)}><CopyIcon />Copy this message</DropdownMenuItem>}
    </>
  }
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
  const file = callFile(item.call)
  const task = output && "Tasks" in output ? output.Tasks : null
  return <>
    {delegated && <DropdownMenuItem asChild><TaskLink taskId={delegated}><ExternalLinkIcon />{OPEN_SUBAGENT}</TaskLink></DropdownMenuItem>}
    {file ? (
      <DropdownMenuItem asChild><PlaceLink place={{ file }} className=""><FolderOpenIcon />Open in workbench</PlaceLink></DropdownMenuItem>
    ) : place && (
      <DropdownMenuItem asChild><PlaceLink place={place} className=""><ExternalLinkIcon />{OPEN_FULL_OUTPUT}</PlaceLink></DropdownMenuItem>
    )}
    {!delegated && task?.map((entry) => <DropdownMenuItem key={entry.task_id} asChild><TaskLink taskId={entry.task_id}><ExternalLinkIcon />{OPEN_SUBAGENT}{task.length > 1 ? ` · ${entry.label}` : ""}</TaskLink></DropdownMenuItem>)}
  </>
}

/** A shell command's own items: its output beside the conversation, and, while it holds its turn and the
 * session takes it, moving it to the background or stopping it, as its view offers. */
function ShellItems({ item, dialog }: { item: ToolItem; dialog: (dialog: Dialog) => void }) {
  const opened = useShellOf(item.id)
  const depth = useNestingDepth()
  const openShell = useApp((state) => state.openShell)
  const backgroundShell = useApp((state) => state.backgroundShell)
  const controls = useApp((state) => opened !== null && takesShellControl(state, opened.sessionId))
  if (opened === null || depth > 0 || !opensOutput(item.call)) return null
  const { sessionId, shell } = opened
  const running = controls && item.call.execution === "running"
  return <>
    <DropdownMenuItem onSelect={() => openShell(sessionId, shell)}><PanelRightOpenIcon />{OPEN_OUTPUT}</DropdownMenuItem>
    {running && <>
      <DropdownMenuItem data-testid="shell-to-background" onSelect={() => void backgroundShell(sessionId, shellCall(shell)).catch((error) => actionFailed(shellRefusal(error)))}><ArrowDownToLineIcon />{BACKGROUND_CHILD}</DropdownMenuItem>
      <DropdownMenuItem variant="destructive" data-testid="stop-shell" onSelect={() => dialog("stop-shell")}><SquareIcon />{STOP_COMMAND}</DropdownMenuItem>
    </>}
  </>
}

function Actions({ item, sessionId, nested, dialog, handOff }: { item: RowItem; sessionId: string; nested: boolean; dialog: (dialog: Dialog) => void; handOff: () => void }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => idle(state, sessionId))
  const prompt = item.type === "message" && item.role === "user"
  const canFork = useApp((state) => forkable(state, sessionId, prompt))
  const last = useApp((state) => state.sessions[sessionId] !== undefined && lastPrompt(state.sessions[sessionId].turns) === item.key)
  const pending = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const fork = useApp((state) => state.forkSession)
  const unrevert = useApp((state) => state.unrevert)
  const addContext = useApp((state) => state.addContext)
  const flat = useContext(CenterContext)?.flat ?? false
  const retry = usePromptRetry(sessionId, item.key)
  const side = useContext(ServicesContext).sideThread
  const actions = rowActions(item, { features, ready, canFork, last, nested, pending, side })
  const anchor = rowAnchor(item)
  const forkAt = forkPoint(anchor, features)
  const quoted: Context = { label: prompt ? CITE_PROMPT : CITE_REPLY, text: item.type === "message" ? item.text : "", source: { kind: "selection" } }
  return <>
    {item.type === "tool" && <ShellItems item={item} dialog={dialog} />}
    <CopyItems item={item} />
    <DropdownMenuItem onSelect={() => dialog("review")}><HighlighterIcon />{ACTION_LABELS.review}</DropdownMenuItem>
    {actions.includes("cite") && item.type === "message" && <>
      <DropdownMenuItem onSelect={() => cite(addContext, sessionId, quoted)}>
        <TextQuoteIcon />{ACTION_LABELS.cite}<DropdownMenuShortcut>{CITE_KEYS}</DropdownMenuShortcut>
      </DropdownMenuItem>
      <DropdownMenuItem onSelect={() => {
        handOff()
        quoteElsewhere(sessionId, quoted)
      }}><MessageSquareQuoteIcon />{QUOTE_ELSEWHERE}</DropdownMenuItem>
    </>}
    {!nested && item.type === "tool" && <ToolLinks item={item} />}
    {actions.some((action) => action !== "cite") && <DropdownMenuSeparator />}
    {actions.includes("edit") && <DropdownMenuItem onSelect={() => dialog("edit")}><PencilIcon />{ACTION_LABELS.edit}</DropdownMenuItem>}
    {actions.includes("retry") && <DropdownMenuItem onSelect={() => void retry.retry()}><RotateCcwIcon />{ACTION_LABELS.retry}</DropdownMenuItem>}
    {forkAt && (actions.includes("forkBefore") || actions.includes("fork")) && (
      <DropdownMenuItem onSelect={() => {
        handOff()
        void fork(sessionId, forkAt, flat ? "tab" : undefined).catch(actionFailed)
      }}><GitForkIcon />{ACTION_LABELS[prompt ? "forkBefore" : "fork"]}</DropdownMenuItem>
    )}
    {actions.includes("revert") && <DropdownMenuItem onSelect={() => dialog("revert")}><Undo2Icon />{ACTION_LABELS.revert}</DropdownMenuItem>}
    {actions.includes("undo") && <DropdownMenuItem onSelect={() => void unrevert(sessionId).then((text) => toast.success(text)).catch(actionFailed)}><Redo2Icon />{ACTION_LABELS.undo}</DropdownMenuItem>}
  </>
}

function RowContents({ rowKey, nested, dialog, handOff }: { rowKey: string; nested: boolean; dialog: (dialog: Dialog) => void; handOff: () => void }) {
  const item = useItem(rowKey)
  const store = useContext(StoreContext)
  const { sessionId } = useContext(ServicesContext)
  if (item?.type !== "message" && item?.type !== "tool") return null
  return store && sessionId ? <Actions item={item} sessionId={sessionId} nested={nested} dialog={dialog} handOff={handOff} /> : <CopyItems item={item} />
}

/** A row's menu. `actions` lead it, as a card's own actions do. */
export function ChatRowMenu({ rowKey, nested = false, actions = [], ...props }: ComponentProps<typeof RowDetails> & { rowKey: string; nested?: boolean; actions?: RowAction[] }) {
  const { sessionId, rootSessionId, childConversation, sideThread } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const store = useContext(StoreContext)
  const [dialog, setDialog] = useState<Dialog>(null)
  const [handedOff, setHandedOff] = useState(false)
  const item = transcript.get().entities[rowKey]
  const at = item?.type === "message" || item?.type === "tool" ? rowAnchor(item) : null
  const child = nested || childConversation === true || sideThread === true || !!sessionId?.includes("/") || (item?.type === "tool" && item.call.subagentId !== null)
  const time = item?.type === "message" || item?.type === "tool" ? rowTime(transcript.get(), item) : null
  const facts = time ? [...props.facts, time] : props.facts
  const label = item?.type === "message" && item.role === "user" ? promptLabel(item.text) : props.label
  const shell = useShellOf(item?.type === "tool" ? item.id : "")
  return <>
    <RowDetails
      {...props}
      label={label}
      restoreFocus={dialog === null && !handedOff}
      facts={facts}
      notes={child ? [...(props.notes ?? []), NESTED_NOTE] : props.notes}
      onOpenChange={(open) => {
        if (open) setHandedOff(false)
        props.onOpenChange?.(open)
      }}
    >
      {actions.length > 0 && <><MenuActions kind="dropdown" actions={actions} beforeSelect={({ movesFocus }) => setHandedOff(Boolean(movesFocus))} /><DropdownMenuSeparator /></>}
      <RowContents rowKey={rowKey} nested={child} dialog={setDialog} handOff={() => setHandedOff(true)} />
    </RowDetails>
    {store && sessionId && !child && dialog === "edit" && <EditPromptDialog sessionId={sessionId} messageKey={rowKey} open onOpenChange={(open) => !open && setDialog(null)} />}
    {store && sessionId && !child && at && dialog === "revert" && <RevertRowDialog sessionId={sessionId} at={at} open onOpenChange={(open) => !open && setDialog(null)} />}
    {store && sessionId && dialog === "review" && (item?.type === "message" || item?.type === "tool") && <ReviewPanel sessionId={rootSessionId ?? splitChildSession(sessionId)?.parent ?? sessionId} sources={reviewSources(item, sessionId)} close={() => setDialog(null)} />}
    {store && shell && dialog === "stop-shell" && (
      <ConfirmAction
        open
        onOpenChange={(open) => !open && setDialog(null)}
        title={`${STOP_COMMAND}?`}
        detail={STOP_FOREGROUND_KEEPS}
        confirm={STOP_COMMAND}
        onConfirm={() => void store.getState().stopShell(shell.sessionId, shellCall(shell.shell)).catch((error) => actionFailed(shellRefusal(error)))}
        testId="confirm-stop-shell"
      />
    )}
  </>
}
