import { useContext, useState } from "react"

import { formatElapsed } from "@/chat/clock"
import { Markdown } from "@/chat/markdown"
import { Details, Entries } from "@/chat/tools/bodies/kit"
import { ToolRow } from "@/chat/tools/row"
import { ServicesContext, useChildCalls } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { TaskLink } from "@/orchestration/task-link"

/** A child's calls, and the way to stop it while it works. */
export function ChildControls({ id, kind, active }: { id: string; kind: "subagent" | "task"; active: boolean }) {
  const { stopChild } = useContext(ServicesContext)
  const [stopping, setStopping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const tools = useChildCalls(id)
  return (
    <div className="flex flex-col gap-2">
      {tools.length > 0 && (
        <Details title={`Open transcript · ${tools.length} calls`}>
          <Entries entries={tools}>{(key) => <ToolRow key={key} id={key} />}</Entries>
        </Details>
      )}
      {active && stopChild && (
        <Button
          size="sm"
          variant="outline"
          className="self-start"
          disabled={stopping}
          onClick={() => {
            setStopping(true)
            setError(null)
            void stopChild(id, kind)
              .catch((error: unknown) => setError(error instanceof Error ? error.message : "Could not stop this work."))
              .finally(() => setStopping(false))
          }}
        >
          {stopping ? "Stopping…" : kind === "task" ? "Stop task" : "Cancel subagent"}
        </Button>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}

export function SubagentCard({ subagent }: { subagent: Subagent }) {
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
