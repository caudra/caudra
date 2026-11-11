import type { ToolCallContent } from "@agentclientprotocol/sdk"
import { ChevronRightIcon } from "lucide-react"
import { memo, useMemo, useState } from "react"

import { Badge } from "@/components/ui/badge"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { brief, clipLines } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import { formatElapsed } from "@/chat/clock"
import { Clock } from "@/chat/clock-leaf"
import { toolCiteLabel } from "@/chat/cite-source"
import { lineDiff } from "@/chat/diff"
import { Markdown } from "@/chat/markdown"
import { BoundedText, More } from "@/chat/show-more"
import { useItem } from "@/chat/transcript"
import type { Execution, ToolItem } from "@/chat/types"
import { cn } from "@/lib/utils"
import { documentMedia, mediaKey } from "@/media/model"
import { MediaRow } from "@/media/row"
import { LiveOutput, StructuredOutput } from "@/chat/cards"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"

export { BoundedText }

export const EXECUTION_LABELS: Record<Execution, string> = {
  drafting: "Drafting",
  queued: "Queued",
  awaitingApproval: "Approval needed",
  running: "Running",
  cancelling: "Cancelling",
  succeeded: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
  unknown: "Status unavailable",
}

const DIFF_STYLES = {
  same: "text-muted-foreground",
  added: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  removed: "bg-red-500/10 text-red-700 dark:text-red-300",
} as const
const DIFF_MARKS = { same: " ", added: "+", removed: "-" } as const

export function Diff({ path, oldText, newText }: { path: string; oldText?: string | null; newText: string }) {
  const [pages, setPages] = useState(1)
  const listed = useMemo(() => lineDiff(oldText ?? "", newText), [oldText, newText])
  const { shown, hidden, uncounted } = clipLines(listed, pages)
  return (
    <div className="flex flex-col overflow-hidden rounded-md border">
      <div className="border-b bg-muted px-2 py-1 font-mono text-xs">{brief(path)}</div>
      <pre className="max-h-96 overflow-auto text-xs leading-5">
        {shown.map((line, index) => (
          <div key={index} data-kind={line.kind} className={cn("px-2 whitespace-pre-wrap", DIFF_STYLES[line.kind])}>
            {DIFF_MARKS[line.kind]} {line.text}
          </div>
        ))}
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}

export function ToolContent({ content }: { content: ToolCallContent }) {
  switch (content.type) {
    case "diff":
      return <Diff path={content.path} oldText={content.oldText} newText={content.newText} />
    case "content":
      return content.content.type === "text" ? (
        <Markdown text={content.content.text} className="max-h-96 overflow-auto text-xs" />
      ) : null
    default:
      return null
  }
}

/** The shell command a call runs, from its input. */
export function commandOf(rawInput: unknown): string | null {
  const input = typeof rawInput === "object" && rawInput !== null ? (rawInput as Record<string, unknown>) : null
  return typeof input?.command === "string" ? input.command : null
}

/** The start of the title, or of the command when the title only repeats
 * the tool's name. */
function summary({ title, toolName, rawInput }: ToolItem["call"]): string {
  return brief(title === "" || title === toolName ? (commandOf(rawInput) ?? title) : title)
}

/** A tool call, collapsed to its name, title, and status until opened. */
export const ToolCard = memo(function ToolCard({ item }: { item: ToolItem }) {
  const [chosenOpen, setOpen] = useState<boolean | null>(null)
  const { call } = item
  const hints = call.structured?.card
  const open = chosenOpen ?? (hints ? hints.write || !hints.collapsed : false)
  const output = call.structured?.output
  const preview = call.structured?.preview
  const live = isOpen(call.execution)
  const command = commandOf(call.rawInput)
  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className="rounded-lg border bg-card text-sm"
      data-testid="tool-card"
      data-cite={toolCiteLabel(call.toolName)}
      data-tool={call.toolName ?? ""}
      data-status={call.execution}
    >
      <CollapsibleTrigger className="flex min-h-11 w-full items-center gap-2 px-3 py-2 text-left">
        <ChevronRightIcon className={cn("size-4 shrink-0", open && "rotate-90")} />
        {call.toolName && <span className="font-mono text-xs font-medium">{call.toolName}</span>}
        <span className="min-w-0 flex-1 truncate text-muted-foreground">{live && hints?.label ? hints.label : summary(call)}</span>
        {call.execution === "running" && call.startedAt !== undefined ? (
          <Clock since={call.startedAt} className="shrink-0 text-xs text-muted-foreground tabular-nums" />
        ) : (
          call.durationMs !== undefined && <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{formatElapsed(call.durationMs)}</span>
        )}
        <Badge variant={call.execution === "failed" ? "destructive" : "secondary"}>
          {EXECUTION_LABELS[call.execution]}
        </Badge>
      </CollapsibleTrigger>
      {(call.structured?.annotation || call.decisions?.length) && <div className="flex flex-wrap items-center gap-2 px-3 pb-2 text-xs text-muted-foreground">
        {call.structured?.annotation && <span>{call.structured.annotation}</span>}
        {call.decisions?.map((decision) => <span key={decision.feature} title={decision.details?.join("\n")} className="rounded bg-muted px-2 py-0.5">{decision.type === "decision" ? decision.summary : `${decision.feature} · ${decision.phase ?? "queued"}`}</span>)}
      </div>}
      <CollapsibleContent className="flex flex-col gap-2 border-t px-3 py-2">
        {command && <CodeBlock text={command} language="shellscript" />}
        {output ? "deferred" in output ? <DeferredBody key={output.handle} id={item.id} deferred={output} /> : <StructuredOutput output={output} />
          : preview && "deferred" in preview ? <DeferredBody key={preview.handle} id={item.id} deferred={preview} />
          : preview?.patch?.length ? <LiveOutput.Provider value><StructuredOutput output={{ Patch: { files: preview.patch } }} /></LiveOutput.Provider>
          : preview?.todos ? <StructuredOutput output={{ TodoList: preview.todos }} />
          : preview?.roster ? <StructuredOutput output={{ Batch: { entries: preview.roster, text: "" } }} />
          : preview?.body ? hints?.live === "markdown" ? <Markdown text={preview.body} /> : <CodeBlock text={preview.body} language={call.toolName === "code" ? "typescript" : "shellscript"} />
          : call.content.length === 0 ? (
          <p className="text-xs text-muted-foreground">No output yet.</p>
        ) : (
          call.content.map((content, index) => <ToolContent key={index} content={content} />)
        )}
        {live && call.tail && <BoundedText text={call.tail} className="max-h-64 overflow-auto font-mono text-xs whitespace-pre-wrap" />}
      </CollapsibleContent>
    </Collapsible>
  )
})

/** The call `id` names in the transcript around it, with the documents it made. */
export const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useItem(id)
  if (item?.type !== "tool") return null
  return (
    <>
      <ToolCard item={item} />
      {documentMedia(item.call.structured?.documents).map((document) => (
        <MediaRow key={mediaKey(document)} item={document} />
      ))}
    </>
  )
})
