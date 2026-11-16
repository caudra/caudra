import { CheckIcon, CircleAlertIcon, EyeIcon, HandIcon, InfoIcon, MessageCircleQuestionIcon, SquareIcon } from "lucide-react"
import { memo, useContext, useState } from "react"

import { attend } from "@/chat/attention"
import { brief } from "@/chat/budget"
import { observationParts } from "@/chat/children/observation"
import { VendorCard } from "@/chat/children/vendor/card"
import { projected } from "@/chat/children/vendor/ids"
import { toolKey } from "@/chat/draft"
import { CITE_PROMPT, CITE_REPLY } from "@/chat/cite-source"
import type { TimelineRow } from "@/chat/timeline"
import { Markdown } from "@/chat/markdown"
import { Thinking } from "@/chat/thinking"
import { useStreaming } from "@/chat/streaming"
import { BoundedText } from "@/chat/show-more"
import { ChildControls } from "@/chat/subagent-card"
import { OutputBody } from "@/chat/tools/bodies/output"
import { WorkGroup } from "@/chat/tools/group"
import { ToolRow } from "@/chat/tools/row"
import { ServicesContext, TranscriptContext, useItem, useMessageText, useTranscript } from "@/chat/transcript"
import type { Ask, MessageItem, NoticeItem, Transcript } from "@/chat/types"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { MediaRow } from "@/media/row"
import { mediaKey } from "@/media/model"
import { PromptAttribution } from "@/composer/prompt-actions"
import { TaskLink } from "@/orchestration/task-link"
import { useCopied } from "@/hooks/use-copied"
import "@/chat/turn/turn.css"

export const ANSWER_ASK = "Answer"
export const ASK_CLOSED = "Closed"
const ASK_KINDS: Record<Ask["kind"], string> = { permission: "Permission", form: "Question", question: "Question" }

function messageOf(transcript: Transcript, id: string): MessageItem | undefined {
  const item = transcript.entities[id]
  return item?.type === "message" ? item : undefined
}

/** The one reader of a message's text, so a chunk of it redraws nothing else. */
const MessageText = memo(function MessageText({ id }: { id: string }) {
  return <Markdown text={useMessageText(id)} streaming={useStreaming(id)} />
})

/** A prompt on a quiet ground with a rail at its left, or an answer as flat
 * prose; each copies itself from a control that shows on hover or focus. */
const MessageRow = memo(function MessageRow({ id, prompt }: { id: string; prompt: boolean }) {
  const { sessionId } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const media = useTranscript((shown) => messageOf(shown, id)?.media)
  const copied = useCopied()
  const what = prompt ? "Prompt" : "Response"
  return (
    <article
      className={prompt ? "chat-prompt" : "chat-reply"}
      data-testid={prompt ? "user-message" : "agent-message"}
      data-cite={prompt ? CITE_PROMPT : CITE_REPLY}
    >
      {prompt && sessionId && <PromptAttribution sessionId={sessionId} messageKey={id} />}
      <MessageText id={id} />
      {media?.map((item) => <MediaRow key={mediaKey(item)} item={item} />)}
      <div className="chat-actions">
        <Button
          size="xs"
          variant="ghost"
          className="text-muted-foreground pointer-coarse:min-h-11"
          title={copied.said ?? undefined}
          aria-label={copied.said ?? `Copy ${what.toLowerCase()}`}
          onClick={() => void copied.copy(messageOf(transcript.get(), id)?.text ?? "", what, true)}
        >
          {copied.said ? <><CheckIcon />Copied</> : "Copy"}
        </Button>
      </div>
    </article>
  )
})

const ThinkingRow = memo(function ThinkingRow({ id }: { id: string }) {
  const item = useItem(id)
  return item?.type === "message" ? <Thinking item={item} /> : null
})

/** A turn's error in full contrast, a stop said plainly, anything else
 * quietly. Never a live region: the turn announcer says a failure once, and
 * a row drawn again or replayed must not say it again. */
export function NoticeRow({ item }: { item: NoticeItem }) {
  if (item.observation) return <ObservationRow text={item.text} />
  const Icon = item.ended === "error" ? CircleAlertIcon : item.ended === "stopped" ? SquareIcon : InfoIcon
  return (
    <p className="chat-notice" data-testid="notice" data-ended={item.ended}>
      <Icon aria-hidden />
      <span className="min-w-0 flex-1 whitespace-pre-wrap">{item.text}</span>
    </p>
  )
}

/** What a child's model was shown: a line that opens to the whole of it. */
function ObservationRow({ text }: { text: string }) {
  const { title, body } = observationParts(text)
  return (
    <details className="chat-notice chat-observation" data-testid="notice" data-observation>
      <summary>
        <EyeIcon aria-hidden />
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

/** An ask in the order it came: while open, the way to the seat that answers
 * it, unless the call it asks about already shows that; once settled, what
 * this page answered. */
function AskRow({ ask, settled, answer }: { ask: Ask; settled: boolean; answer?: string }) {
  const asked = useItem(ask.kind === "permission" ? toolKey(ask.toolCall.toolCallId) : "")
  if (!settled && asked?.type === "tool" && asked.call.execution === "awaitingApproval" && !projected(asked)) return null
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

/** Every other kind of row, which shows one item whole. */
const EventRow = memo(function EventRow({ id }: { id: string }) {
  const item = useItem(id)
  const [expanded, setExpanded] = useState(false)
  if (item === undefined) return null
  switch (item.type) {
    case "notice":
      return <NoticeRow item={item} />
    case "compaction":
      return (
        <p className="border-y py-2 text-center text-xs text-muted-foreground" role="status">
          {item.complete ? "Context compacted" : "Compacting context…"}
        </p>
      )
    case "plan":
      return (
        <div data-testid="plan">
          <OutputBody output={{ TodoList: item.entries }} scope={item.key} />
        </div>
      )
    case "subagent":
      return <VendorCard subagent={item.subagent} />
    case "task":
      return (
        <section
          className="flex flex-col gap-2 rounded-lg border p-3 text-xs"
          data-testid="background-task"
        >
          <div className="flex items-center justify-between">
            <span className="font-mono">{item.task.taskId}</span>
            <Badge variant="secondary">{item.task.state ?? "running"}</Badge>
          </div>
          {item.task.command && <CodeBlock text={item.task.command} language="shellscript" />}
          {item.task.output && (
            <BoundedText
              text={item.task.output}
              className="max-h-64 overflow-auto whitespace-pre-wrap"
            />
          )}
          {item.task.exitCode !== null && item.task.exitCode !== undefined && (
            <p>Exit {item.task.exitCode}</p>
          )}
          {item.task.signal !== null && item.task.signal !== undefined && (
            <p>Signal {item.task.signal}</p>
          )}
          {item.task.truncated && (
            <p>Output truncated · {item.task.outputTotalBytes?.toLocaleString()} bytes total</p>
          )}
          <ChildControls
            id={item.task.taskId}
            kind="task"
            active={
              !item.task.state || ["queued", "running", "cancelling"].includes(item.task.state)
            }
          />
          <TaskLink taskId={item.task.taskId} />
        </section>
      )
    case "ask":
      return <AskRow ask={item.ask} settled={item.settled} answer={item.answer} />
    case "deferred-event":
      return "deferred" in item.notification.event ? (
        <details>
          <summary className="text-xs">Additional event details</summary>
          {expanded && (
            <DeferredBody id={item.notification.eventId ?? ""} deferred={item.notification.event} />
          )}
          <Button size="sm" variant="ghost" onClick={() => setExpanded(true)}>
            Load details
          </Button>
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
