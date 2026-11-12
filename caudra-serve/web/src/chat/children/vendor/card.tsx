import { formatElapsed } from "@/chat/clock"
import { Markdown } from "@/chat/markdown"
import { ChildControls } from "@/chat/subagent-card"
import { Details } from "@/chat/tools/bodies/kit"
import type { Subagent } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { TaskLink } from "@/orchestration/task-link"

import { useParent } from "../source"
import { cardKind } from "./links"

/** The Vendor child the delegating call started, where it started one. */
export function useVendorChild(subagentId: string | undefined): Subagent | undefined {
  return useParent((session) => {
    const row = subagentId === undefined ? undefined : session?.subagents.find((candidate) => candidate.id === subagentId)
    return cardKind(row) === "vendor" ? row : undefined
  })
}

/** A Vendor child's card, a row of the parent's timeline, or under the call that started it after a reload. */
export function VendorCard({ subagent }: { subagent: Subagent }) {
  return (
    <section className="flex flex-col gap-2 rounded-lg border p-3 text-xs" data-testid="subagent" data-state={subagent.state}>
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 break-words font-medium">{subagent.label}</span>
        <Badge variant={subagent.state === "failed" ? "destructive" : "secondary"}>{subagent.state}</Badge>
      </div>
      <p className="font-mono text-muted-foreground">{subagent.id}</p>
      <p className="text-muted-foreground">
        {subagent.model}
        {subagent.toolCalls !== undefined && ` · ${subagent.toolCalls} calls`}
        {subagent.durationMs !== undefined && ` · ${formatElapsed(subagent.durationMs)}`}
        {subagent.promptId && ` · prompt ${subagent.promptId}`}
      </p>
      {subagent.activity && <p>{subagent.activity}</p>}
      {subagent.tokens !== null && <p>{subagent.tokens.toLocaleString()} tokens</p>}
      {subagent.error && <p className="text-destructive">{subagent.error}</p>}
      <ChildControls id={subagent.id} kind="subagent" active={subagent.state === "working"} />
      <TaskLink taskId={subagent.id} />
      {subagent.state === "working" && <TaskLink taskId={subagent.id}>Guide</TaskLink>}
      {subagent.output && (
        <Details title="Agent report">
          <Markdown text={subagent.output} />
        </Details>
      )}
    </section>
  )
}
