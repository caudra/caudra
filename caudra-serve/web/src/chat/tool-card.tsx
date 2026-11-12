import type { ToolCallContent } from "@agentclientprotocol/sdk"
import { useMemo, useState } from "react"

import { brief, clipLines } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import { lineDiff } from "@/chat/diff"
import { Markdown } from "@/chat/markdown"
import { BoundedText, More } from "@/chat/show-more"
import { commandOf } from "@/chat/tools/model"
import type { ToolItem } from "@/chat/types"
import { cn } from "@/lib/utils"
import { LiveOutput, StructuredOutput } from "@/chat/cards"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"

export { BoundedText }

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

/** What a call shows under its header: its command, its output or the
 * preview of it, and while it runs, the tail of what it prints. */
export function ToolBody({ item }: { item: ToolItem }) {
  const { call } = item
  const hints = call.structured?.card
  const output = call.structured?.output
  const preview = call.structured?.preview
  const command = commandOf(call.rawInput)
  return (
    <>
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
      {isOpen(call.execution) && call.tail && <BoundedText text={call.tail} className="tool-tail" />}
      {call.decisions?.map((decision) => (
        <p key={decision.feature} title={decision.details?.join("\n")} className="text-xs text-muted-foreground">
          {decision.type === "decision" ? decision.summary : `${decision.feature} · ${decision.phase ?? "queued"}`}
        </p>
      ))}
    </>
  )
}
