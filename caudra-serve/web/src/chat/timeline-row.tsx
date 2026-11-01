import { memo, useContext, useEffect, useRef, useState } from "react"

import { CITE_PROMPT, CITE_REPLY, CITE_THINKING } from "@/chat/cite-source"
import type { TimelineRow } from "@/chat/timeline"
import type { MessageItem, ToolItem } from "@/chat/types"
import { Markdown } from "@/chat/markdown"
import { BoundedText, ToolCard } from "@/chat/tool-card"
import { CardContext, ChildControls, StructuredOutput, SubagentCard } from "@/chat/cards"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { MediaRow } from "@/media/row"
import { documentMedia, mediaKey } from "@/media/model"
import { EditPromptAction, RetryPromptAction } from "@/composer/prompt-actions"
import { ForkButton } from "@/sessions/fork-button"
import { TaskLink } from "@/orchestration/task-link"

const THINKING_LINES = 8
const THINKING_CHARS = 4096

function ToolWithDocuments({ item }: { item: ToolItem }) {
  return <><ToolCard item={item} />{documentMedia(item.call.structured?.documents).map(document => <MediaRow key={mediaKey(document)} item={document} />)}</>
}

function Thinking({ item }: { item: MessageItem }) {
  const [expanded, setExpanded] = useState(false)
  const window = useRef<HTMLPreElement>(null)
  const lines = item.text.slice(-THINKING_CHARS).split("\n")
  const hidden = Math.max(0, lines.length - THINKING_LINES)
  useEffect(() => {
    if (window.current && !expanded) window.current.scrollTop = window.current.scrollHeight
  }, [item.text, expanded])
  return (
    <section
      className="rounded-md border-l-2 pl-3 text-xs text-muted-foreground"
      data-testid="thought"
      data-cite={CITE_THINKING}
    >
      <div className="flex items-center gap-2">
        <Button
          variant="ghost"
          size="sm"
          className="px-0"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          Reasoning
        </Button>
        {item.durationMs !== undefined && <span>{(item.durationMs / 1000).toFixed(1)}s</span>}
        {!expanded && hidden > 0 && <span>{hidden} earlier lines</span>}
        {!expanded && item.text.length > THINKING_CHARS && <span>Earlier reasoning hidden</span>}
      </div>
      {expanded ? (
        <BoundedText
          text={item.text}
          className="max-h-80 overflow-auto font-sans whitespace-pre-wrap"
        />
      ) : (
        <pre ref={window} className="max-h-24 overflow-hidden font-sans whitespace-pre-wrap">
          {lines.slice(-THINKING_LINES).join("\n")}
        </pre>
      )}
    </section>
  )
}

export const TimelineItem = memo(function TimelineItem({ row }: { row: TimelineRow }) {
  const { sessionId } = useContext(CardContext)
  const [expanded, setExpanded] = useState<boolean | null>(null)
  const [copied, setCopied] = useState(false)
  if (row.kind === "work-group") {
    const open = expanded ?? row.active
    return (
      <section className="rounded-lg border bg-muted/20" data-testid="work-group">
        <button
          className="flex min-h-11 w-full items-center gap-2 px-3 py-2 text-left text-xs"
          aria-expanded={open}
          onClick={() => setExpanded(!open)}
        >
          <span aria-hidden>{open ? "▾" : "▸"}</span>
          <span className="min-w-0 flex-1 break-words">{row.summary}</span>
          <Badge variant={row.failed ? "destructive" : "secondary"}>
            {row.failed ? "Needs attention" : row.active ? "Working" : `${row.tools.length} calls`}
          </Badge>
        </button>
        {open && (
          <div className="flex flex-col gap-2 border-t p-2">
            {row.tools.map((item) => (
              <ToolWithDocuments key={item.key} item={item} />
            ))}
          </div>
        )}
      </section>
    )
  }
  const item = row.item
  switch (item.type) {
    case "tool":
      return <ToolWithDocuments item={item} />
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
          <summary className="cursor-pointer text-xs">Additional event details</summary>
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
    case "message":
      if (item.role === "thought") return <Thinking item={item} />
      return (
        <article
          className={
            item.role === "user"
              ? "ml-auto w-fit max-w-[90%] rounded-lg bg-muted px-3 py-2 text-sm"
              : "text-sm leading-6"
          }
          data-testid={item.role === "user" ? "user-message" : "agent-message"}
          data-cite={item.role === "user" ? CITE_PROMPT : CITE_REPLY}
        >
          <Markdown text={item.text} />
          {item.media?.map(media => <MediaRow key={mediaKey(media)} item={media} />)}
          <Button
            size="sm"
            variant="ghost"
            className="mt-1 px-1 text-xs text-muted-foreground"
            aria-label={`Copy ${item.role === "user" ? "prompt" : "response"}`}
            onClick={() => {
              void navigator.clipboard.writeText(item.text).then(
                () => setCopied(true),
                () => setCopied(false)
              )
            }}
          >
            {copied ? "Copied" : "Copy"}
          </Button>
          {item.role === "user" && sessionId && <EditPromptAction sessionId={sessionId} messageKey={item.key} />}
          {item.role === "user" && sessionId && <RetryPromptAction sessionId={sessionId} messageKey={item.key} />}
          {item.role === "user" && <ForkButton messageKey={item.key} />}
        </article>
      )
  }
})
