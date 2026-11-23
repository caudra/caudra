import { BotIcon, ChevronsDownUpIcon, CircleAlertIcon, CircleCheckIcon, EyeIcon, HandIcon, InfoIcon, ListTreeIcon, MessageCircleQuestionIcon, SquareIcon, SquareTerminalIcon, TriangleAlertIcon } from "lucide-react"
import { memo, useContext, useState } from "react"

import type { TaskReport } from "@/acp/tasks"
import { attend } from "#web/chat/attention"
import { AsideFacts, ThreadBreak } from "#web/btw/prompt"
import { brief } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import { Activity, CardTitle, ChildFrame, ChildSummary, Facts } from "#web/chat/children/delegation-card"
import { observationParts } from "@/chat/observation"
import { VendorCard } from "#web/chat/children/vendor/card"
import { projected } from "@/chat/children/vendor/ids"
import { toolKey } from "@/chat/draft"
import { CITE_PROMPT, CITE_REPLY } from "@/chat/cite-words"
import { CHILD_DETAILS } from "@/chat/children/words"
import type { TimelineRow } from "@/chat/timeline"
import { Markdown } from "#web/chat/markdown"
import { reviewParts } from "@/chat/review"
import { ReviewCard } from "#web/chat/review-card"
import { messageDetails } from "@/chat/message-details"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { ROW_LABELS } from "@/chat/row-actions"
import { Thinking } from "#web/chat/thinking"
import { useStreaming } from "@/chat/streaming"
import { BoundedText } from "#web/chat/show-more"
import { ChildCalls, ChildMenu } from "#web/chat/subagent-card"
import { WorkGroup } from "#web/chat/tools/group"
import { DecisionChips } from "#web/chat/tools/decisions"
import { holdsAnswers, STATE_LABELS } from "@/chat/tools/model"
import { ToolRow } from "#web/chat/tools/row"
import { ServicesContext, useItem, useMessageText, useTranscript } from "@/chat/transcript"
import { secretQuestion } from "@/chat/question"
import { RUNNING_TASK, TASK_EXECUTIONS } from "@/chat/shell-view"
import { OpenShell } from "#web/chat/shells/open-shell"
import type { Ask, MessageItem, NoticeItem, ToolCallState, Transcript } from "@/chat/types"
import { CodeBlock } from "#web/chat/code-block"
import { DeferredBody } from "#web/chat/deferred-output"
import { Details } from "#web/chat/tools/bodies/kit"
import { stateTone } from "#web/components/surfaces/status-pill"
import { Button, buttonVariants } from "#web/components/ui/button"
import { cn } from "#web/lib/utils"
import { MediaRow } from "#web/media/row"
import { mediaKey } from "@/media/model"
import { PromptAttribution } from "#web/composer/prompt-actions"
import { OPEN_IN_TASKS, TaskLink } from "#web/orchestration/task-link"
import { CommissionCard } from "#web/watch/commission-card"
import "#web/chat/turn/turn.css"

export const ANSWER_ASK = "Answer"
export const ASK_CLOSED = "Closed"
export const BACKGROUND_TASK = "Background task"
export const COMPACTED = "Context compacted"
const COMPACTING = "Compacting context…"
export const EVENT_DETAILS = "Additional event details"
const ASK_KINDS: Record<Ask["kind"], string> = { permission: "Permission", form: "Question", question: "Question" }
const NOTICE_ICONS = { info: InfoIcon, success: CircleCheckIcon, warning: TriangleAlertIcon, error: CircleAlertIcon, autopilot: BotIcon }
const COMMAND_LANGUAGE = "shellscript"
/** The way to a background task in Tasks, drawn as the button a child's card opens its conversation with. */
const TASKS_BUTTON = cn(buttonVariants({ variant: "outline", size: "xs" }), "min-h-0 no-underline max-md:min-h-11 pointer-coarse:min-h-11")

function messageOf(transcript: Transcript, id: string): MessageItem | undefined {
  const item = transcript.entities[id]
  return item?.type === "message" ? item : undefined
}

/** The one reader of a message's text, so a chunk of it redraws nothing else. */
const MessageText = memo(function MessageText({ id }: { id: string }) {
  const text = useMessageText(id)
  const streaming = useStreaming(id)
  const role = useTranscript((shown) => messageOf(shown, id)?.role)
  if (role !== "user") return <Markdown text={text} streaming={streaming} />
  return reviewParts(text).map((part, index) => part.notes ? <ReviewCard key={index} notes={part.notes} /> : <Markdown key={index} text={part.text} streaming={streaming} />)
})

/** A prompt on a quiet ground, or an answer as flat prose. */
const MessageRow = memo(function MessageRow({ id, prompt }: { id: string; prompt: boolean }) {
  const { sessionId } = useContext(ServicesContext)
  const media = useTranscript((shown) => messageOf(shown, id)?.media)
  const decisions = useTranscript((shown) => messageOf(shown, id)?.decisions)
  const model = useTranscript((shown) => (prompt ? undefined : messageOf(shown, id)?.model))
  const thinking = useTranscript((shown) => (prompt ? undefined : messageOf(shown, id)?.thinking))
  const commission = useTranscript((shown) => (prompt ? messageOf(shown, id)?.commission : undefined))
  const aside = useTranscript((shown) => (prompt ? messageOf(shown, id)?.aside : undefined))
  const details = messageDetails({ model, thinking })
  const detailsKey = useRowDetailsKey(details, true)
  return <>
    {aside?.threadBreak && <ThreadBreak />}
    <article
      className={cn(prompt ? "chat-prompt" : "chat-reply", aside?.unseen && "text-muted-foreground")}
      data-testid={aside ? "btw-exchange" : prompt ? "user-message" : "agent-message"}
      data-outcome={aside?.outcome}
      data-cite={prompt ? CITE_PROMPT : CITE_REPLY}
      {...detailsKey.row}
    >
      <ChatRowMenu rowKey={id} {...details} label={prompt ? ROW_LABELS.prompt : ROW_LABELS.reply} placement="gutter" {...detailsKey.control} />
      {aside ? <AsideFacts aside={aside} /> : prompt && sessionId && <PromptAttribution sessionId={sessionId} messageKey={id} />}
      <MessageText id={id} />
      {media?.map((item) => <MediaRow key={mediaKey(item)} item={item} />)}
      {commission && <CommissionCard id={commission} />}
      <DecisionChips decisions={decisions} />
    </article>
  </>
})

const ThinkingRow = memo(function ThinkingRow({ id }: { id: string }) {
  const item = useItem(id)
  return item?.type === "message" ? <Thinking item={item} /> : null
})

/** Not a live region: the turn announcer says a failure once, not again on replay. */
export function NoticeRow({ item }: { item: NoticeItem }) {
  if (item.observation) return <ObservationRow item={item} />
  const Icon = item.ended === "stopped" ? SquareIcon : NOTICE_ICONS[item.ended ?? item.tone ?? "info"]
  return (
    <p className="chat-notice" data-testid="notice" data-ended={item.ended} data-tone={item.tone}>
      <Icon aria-hidden />
      <span className="min-w-0 flex-1 whitespace-pre-wrap">{item.text}</span>
      <DecisionChips decisions={item.decisions} />
    </p>
  )
}

function ObservationRow({ item }: { item: NoticeItem }) {
  const { title, body } = observationParts(item.text)
  const Icon = item.tone && item.tone !== "info" ? NOTICE_ICONS[item.tone] : EyeIcon
  return (
    <details className="chat-notice chat-observation" data-testid="notice" data-observation data-tone={item.tone}>
      <summary>
        <Icon aria-hidden />
        <span className="min-w-0 flex-1 truncate">{title}</span>
      </summary>
      {body && <p className="whitespace-pre-wrap break-words">{body}</p>}
    </details>
  )
}

function askSubject(ask: Ask): string {
  if (ask.kind === "permission") return ask.toolCall.title || "Permission requested"
  if (ask.kind === "question") return ask.source?.message ?? ask.questions[0]?.question ?? ask.message
  return ask.message
}

/** The call an ask is about, or the `question` call that asked it, whose card may say what the ask row would. */
function askedCall(ask: Ask): string {
  if (ask.kind === "permission") return toolKey(ask.toolCall.toolCallId)
  return ask.kind === "question" && ask.callId !== undefined ? toolKey(ask.callId) : ""
}

/** Whether the card of the call that asked the agent's own question shows
 * the answers, or will once the call ends with them. A secret, a server's
 * form, and a question put off keep their row. */
function answersOnCard(ask: Ask, call: ToolCallState): boolean {
  if (ask.kind !== "question" || ask.source !== null || secretQuestion(ask.questions) !== null) return false
  return isOpen(call.execution) || holdsAnswers(call)
}

/** An ask in the order it came: while open, the way to the seat that answers
 * it, unless the call it asks about already shows that; once settled, what
 * this page answered, unless the card of the question call that asked shows
 * the answers. */
function AskRow({ ask, settled, answer }: { ask: Ask; settled: boolean; answer?: string }) {
  const asked = useItem(askedCall(ask))
  const call = asked?.type === "tool" && !projected(asked) ? asked.call : null
  if (!settled && ask.kind === "permission" && call?.execution === "awaitingApproval") return null
  if (settled && call !== null && answersOnCard(ask, call)) return null
  const Icon = ask.kind === "permission" ? HandIcon : MessageCircleQuestionIcon
  return (
    <div className="chat-ask" data-testid="inline-ask" data-settled={settled}>
      <Icon aria-hidden />
      <span className="flex-none font-medium">{ASK_KINDS[ask.kind]}</span>
      <span className="chat-ask-what">{brief(askSubject(ask))}</span>
      {settled ? (
        <span className="chat-ask-answer">{answer ?? ASK_CLOSED}</span>
      ) : (
        <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => attend(ask.requestId)}>
          {ANSWER_ASK}
        </Button>
      )}
    </div>
  )
}

/** The last line `text` holds that says anything. */
function lastLine(text: string): string {
  const trimmed = text.trimEnd()
  return trimmed.slice(trimmed.lastIndexOf("\n") + 1)
}

/** A command the agent left running, drawn as a child's card is: the first
 * line of what it runs, how it stands, the last line it printed, and the way
 * to it in Tasks; the whole command, its output and how it ended fold under
 * Details. */
function BackgroundTaskRow({ task }: { task: TaskReport }) {
  const state = task.state ?? RUNNING_TASK
  const execution = TASK_EXECUTIONS[state] ?? "unknown"
  const target = task.command?.split("\n", 1)[0] ?? task.taskId
  const [said, say] = useState<string | null>(null)
  const { sessionId, childConversation } = useContext(ServicesContext)
  const callId = childConversation ? undefined : task.toolCallId
  return (
    <ChildFrame data-testid="background-task" data-state={state} tone={execution === "failed" ? "failed" : null} head={
      <>
        <CardTitle icon={SquareTerminalIcon} kind={BACKGROUND_TASK} label={target} mono status={STATE_LABELS[execution]} tone={stateTone(state)} live={execution === "running"} />
        <ChildMenu id={task.taskId} kind="task" label={target} active={isOpen(execution)} say={say} />
      </>
    }>
      <ChildSummary line={task.output && <Activity text={lastLine(task.output)} mono />} said={said}>
        {sessionId !== undefined && callId !== undefined && <OpenShell sessionId={sessionId} shell={{ callId, lane: null, taskId: task.taskId }} label />}
        <TaskLink taskId={task.taskId} className={TASKS_BUTTON}>
          <ListTreeIcon aria-hidden />
          {OPEN_IN_TASKS}
        </TaskLink>
      </ChildSummary>
      <Details title={CHILD_DETAILS}>
        {task.command && <CodeBlock text={task.command} language={COMMAND_LANGUAGE} numbered />}
        {task.output && <BoundedText text={task.output} className="tool-tail" live={isOpen(execution)} />}
        <Facts
          facts={[
            task.command ? task.taskId : undefined,
            task.exitCode != null ? `Exit ${task.exitCode}` : undefined,
            task.signal != null ? `Signal ${task.signal}` : undefined,
            task.truncated ? `Output truncated · ${task.outputTotalBytes?.toLocaleString()} bytes total` : undefined,
          ]}
        />
        <ChildCalls id={task.taskId} />
      </Details>
    </ChildFrame>
  )
}

/** Every other kind of row, which shows one item whole. */
const EventRow = memo(function EventRow({ id }: { id: string }) {
  const item = useItem(id)
  const [expanded, setExpanded] = useState(false)
  if (item === undefined) return null
  switch (item.type) {
    case "decision":
      return <DecisionChips decisions={item.decisions} />
    case "notice":
      return <NoticeRow item={item} />
    case "compaction":
      return (
        <div className="chat-notice" data-testid="compaction">
          <ChevronsDownUpIcon aria-hidden />
          <span role="status" className="min-w-0 flex-1">{item.complete ? COMPACTED : COMPACTING}</span>
          <DecisionChips decisions={item.decisions} />
        </div>
      )
    case "subagent":
      return <VendorCard subagent={item.subagent} />
    case "task":
      return <><BackgroundTaskRow task={item.task} /><DecisionChips decisions={item.decisions} /></>
    case "ask":
      return <AskRow ask={item.ask} settled={item.settled} answer={item.answer} />
    case "deferred-event":
      return "deferred" in item.notification.event ? (
        <details
          className="chat-notice chat-observation"
          onToggle={(event) => {
            if (event.currentTarget.open) setExpanded(true)
          }}
        >
          <summary>
            <InfoIcon aria-hidden />
            <span className="min-w-0 flex-1 truncate">{EVENT_DETAILS}</span>
          </summary>
          {expanded && (
            <div className="mt-1 pl-5.5">
              <DeferredBody id={item.notification.eventId ?? ""} deferred={item.notification.event} />
            </div>
          )}
        </details>
      ) : null
    default:
      return null
  }
})

export const TimelineItem = memo(function TimelineItem({ row }: { row: TimelineRow }) {
  switch (row.kind) {
    case "work-group":
      return <WorkGroup row={row} />
    case "prompt":
    case "reply":
      return <MessageRow id={row.id} prompt={row.kind === "prompt"} />
    case "thinking":
      return <ThinkingRow id={row.id} />
    case "tool":
      return <ToolRow id={row.id} />
    default:
      return <EventRow id={row.id} />
  }
})
