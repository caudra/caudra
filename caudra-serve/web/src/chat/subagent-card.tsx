import { useContext, useState } from "react"

import { Details, Entries } from "@/chat/tools/bodies/kit"
import { ToolRow } from "@/chat/tools/row"
import { ServicesContext, useChildCalls } from "@/chat/transcript"
import { Button } from "@/components/ui/button"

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
