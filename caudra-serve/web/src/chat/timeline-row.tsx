import { memo, useContext, useMemo, useState } from "react"

import { CITE_PROMPT, CITE_REPLY } from "@/chat/cite-source"
import { groupFacts, type GroupRow, type TimelineRow } from "@/chat/timeline"
import { Markdown } from "@/chat/markdown"
import { Thinking } from "@/chat/thinking"
import { useStreaming } from "@/chat/streaming"
import { BoundedText, ToolRow } from "@/chat/tool-card"
import { ServicesContext, TranscriptContext, useItem, useMessageText, useTools, useTranscript } from "@/chat/transcript"
import type { MessageItem, Transcript } from "@/chat/types"
import { ChildControls, StructuredOutput, SubagentCard } from "@/chat/cards"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { MediaRow } from "@/media/row"
import { mediaKey } from "@/media/model"
import { EditPromptAction, PromptAttribution, RetryPromptAction, RevertPromptAction } from "@/composer/prompt-actions"
import { ForkButton } from "@/sessions/fork-button"
import { TaskLink } from "@/orchestration/task-link"
import { copyText } from "@/lib/clipboard"

/** A run of collapsed calls under one header, which reads what it says from
 * the calls themselves, so a call that changes redraws the header and that call alone. */
const WorkGroup = memo(function WorkGroup({ row }: { row: GroupRow }) {
  const [expanded, setExpanded] = useState<boolean | null>(null)
  const tools = useTools(row.ids)
  const facts = useMemo(() => groupFacts(tools), [tools])
  const open = expanded ?? facts.active
  return (
    <section className="rounded-lg border bg-muted/20" data-testid="work-group">
      <button
        className="flex min-h-11 w-full items-center gap-2 px-3 py-2 text-left text-xs"
        aria-expanded={open}
        onClick={() => setExpanded(!open)}
      >
        <span aria-hidden>{open ? "▾" : "▸"}</span>
        <span className="min-w-0 flex-1 break-words">{facts.summary}</span>
        <Badge variant={facts.failed ? "destructive" : "secondary"}>
          {facts.failed ? "Needs attention" : facts.active ? "Working" : `${facts.count} calls`}
        </Badge>
      </button>
      {open && (
        <div className="flex flex-col gap-2 border-t p-2">
          {row.ids.map((id) => (
            <ToolRow key={id} id={id} />
          ))}
        </div>
      )}
    </section>
  )
})

function messageOf(transcript: Transcript, id: string): MessageItem | undefined {
  const item = transcript.entities[id]
  return item?.type === "message" ? item : undefined
}

/** The one reader of a message's text, so a chunk of it redraws nothing else. */
const MessageText = memo(function MessageText({ id }: { id: string }) {
  return <Markdown text={useMessageText(id)} streaming={useStreaming(id)} />
})

const MessageRow = memo(function MessageRow({ id, prompt }: { id: string; prompt: boolean }) {
  const { sessionId } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const media = useTranscript((shown) => messageOf(shown, id)?.media)
  const [copied, setCopied] = useState(false)
  return (
    <article
      className={prompt ? "ml-auto w-fit max-w-[90%] rounded-lg bg-muted px-3 py-2 text-sm" : "text-sm leading-6"}
      data-testid={prompt ? "user-message" : "agent-message"}
      data-cite={prompt ? CITE_PROMPT : CITE_REPLY}
    >
      {prompt && sessionId && <PromptAttribution sessionId={sessionId} messageKey={id} />}
      <MessageText id={id} />
      {media?.map((item) => <MediaRow key={mediaKey(item)} item={item} />)}
      <Button
        size="sm"
        variant="ghost"
        className="mt-1 px-1 text-xs text-muted-foreground"
        aria-label={`Copy ${prompt ? "prompt" : "response"}`}
        onClick={() => {
          void copyText(messageOf(transcript.get(), id)?.text ?? "").then(
            () => setCopied(true),
            () => setCopied(false)
          )
        }}
      >
        {copied ? "Copied" : "Copy"}
      </Button>
      {prompt && sessionId && <EditPromptAction sessionId={sessionId} messageKey={id} />}
      {prompt && sessionId && <RetryPromptAction sessionId={sessionId} messageKey={id} />}
      {prompt && sessionId && <RevertPromptAction sessionId={sessionId} messageKey={id} />}
      {prompt && <ForkButton messageKey={id} />}
    </article>
  )
})

const ThinkingRow = memo(function ThinkingRow({ id }: { id: string }) {
  const item = useItem(id)
  return item?.type === "message" ? <Thinking item={item} /> : null
})

/** Every other kind of row, which shows one item whole. */
const EventRow = memo(function EventRow({ id }: { id: string }) {
  const item = useItem(id)
  const [expanded, setExpanded] = useState(false)
  if (item === undefined) return null
  switch (item.type) {
    case "notice":
      return (
        <p className="text-center text-xs text-muted-foreground" data-testid="notice">
          {item.text}
        </p>
      )
    case "compaction":
      return (
        <p className="border-y py-2 text-center text-xs text-muted-foreground" role="status">
          {item.complete ? "Context compacted" : "Compacting context…"}
        </p>
      )
    case "plan":
      return (
        <div data-testid="plan">
          <StructuredOutput output={{ TodoList: item.entries }} />
        </div>
      )
    case "subagent":
      return <SubagentCard subagent={item.subagent} />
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
      return (
        <section
          className="rounded-lg border border-amber-500/50 p-3 text-xs"
          data-testid="inline-ask"
        >
          <p className="font-medium">
            {item.ask.kind === "permission"
              ? item.ask.toolCall.title || "Permission requested"
              : item.ask.message}
          </p>
          <p className="mt-1 text-muted-foreground">
            {item.settled
              ? "Request resolved."
              : "Respond using the controls below the conversation."}
          </p>
        </section>
      )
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
    case "usage": {
      const { usage, costUsd, model } = item.event
      return (
        <footer
          className="flex flex-wrap gap-x-3 gap-y-1 border-t pt-2 text-xs text-muted-foreground"
          data-testid="turn-usage"
        >
          <span>{model}</span>
          <span>
            {usage.input_tokens.toLocaleString()} in · {usage.output_tokens.toLocaleString()} out
          </span>
          {usage.cache_read_input_tokens > 0 && (
            <span>{usage.cache_read_input_tokens.toLocaleString()} cached</span>
          )}
          {costUsd !== null && <span>${costUsd.toFixed(4)}</span>}
        </footer>
      )
    }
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
