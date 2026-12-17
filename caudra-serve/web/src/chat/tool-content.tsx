import type { ToolCallContent } from "@agentclientprotocol/sdk"
import { useMemo, useState } from "react"

import { brief, clipLines } from "@/chat/budget"
import { lineDiff } from "@/chat/diff"
import { PREVIEW_MIME } from "@/headless/asks"
import { Markdown } from "#web/chat/markdown"
import { More } from "#web/chat/show-more"
import { cn } from "#web/lib/utils"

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

/** A call's plain ACP content, which a server without structured output sends instead. */
export function ToolContent({ content }: { content: ToolCallContent }) {
  switch (content.type) {
    case "diff":
      return <Diff path={content.path} oldText={content.oldText} newText={content.newText} />
    case "content":
      switch (content.content.type) {
        case "text":
          return <Markdown text={content.content.text} className="max-h-96 overflow-auto text-xs" />
        case "image":
          return content.content.mimeType === PREVIEW_MIME ? (
            <img
              data-testid="content-image"
              src={`data:${PREVIEW_MIME};base64,${content.content.data}`}
              alt=""
              className="max-h-96 max-w-full self-start rounded-md border object-contain"
            />
          ) : null
        default:
          return null
      }
    default:
      return null
  }
}
