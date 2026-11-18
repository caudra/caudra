import { useContext, useState } from "react"

import { BackgroundChild } from "#web/chat/children/background-child"
import { Details, Entries } from "#web/chat/tools/bodies/kit"
import { ToolRow } from "#web/chat/tools/row"
import { ServicesContext, useChildCalls } from "@/chat/transcript"
import { Button } from "#web/components/ui/button"

export function openTranscriptText(calls: number): string {
  return `Open transcript · ${calls} calls`
}

/** A child's calls, and the ways to stop it or move it to the background while it works. */
export function ChildControls({ id, kind, active, background = false }: { id: string; kind: "subagent" | "task"; active: boolean; background?: boolean }) {
  const { sessionId, stopChild } = useContext(ServicesContext)
  const [stopping, setStopping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const tools = useChildCalls(id)
  return (
    <div className="flex flex-col gap-2">
      {tools.length > 0 && (
        <Details title={openTranscriptText(tools.length)}>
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
      {active && !background && stopChild && sessionId !== undefined && kind === "subagent" && (
        <BackgroundChild sessionId={sessionId} subagentId={id} size="sm" className="self-start pointer-coarse:min-h-11" say={setError} />
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}
