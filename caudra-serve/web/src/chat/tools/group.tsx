import { ChevronRightIcon, LayersIcon } from "lucide-react"
import { memo, useContext, useMemo } from "react"

import type { GroupRow } from "@/chat/timeline"
import { StateSlot } from "@/chat/tools/header"
import { problemOf } from "@/chat/tools/model"
import { useOpen } from "@/chat/tools/pins"
import { ToolRow } from "@/chat/tools/row"
import { workSummary } from "@/chat/tools/summary"
import { ServicesContext, useTools, useTranscript } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"

/** Whether a folded run still shows the call: it failed, or finished but went wrong. */
function standsOut({ call }: ToolItem): boolean {
  return call.execution === "failed" || problemOf(call) !== null
}

/** A run of calls under one sentence, which reads what it says from the calls
 * themselves, so a call that changes redraws the sentence and that call alone.
 * It shows its calls while any runs or its turn does, and once open stays
 * open; folded, it still shows the calls that failed or went wrong. A run of
 * one draws the same shape without its sentence, so its call keeps its node
 * when a second joins. */
export const WorkGroup = memo(function WorkGroup({ row }: { row: GroupRow }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const tools = useTools(row.ids)
  const summary = useMemo(() => workSummary(tools), [tools])
  const running = useTranscript((transcript) => transcript.turns.byId[row.turn]?.state === "running")
  const [open, setOpen] = useOpen(`${sessionId}:${row.key}`, summary.open > 0 || running)
  const single = row.ids.length === 1
  const shown = single || open ? row.ids : tools.flatMap((tool) => (standsOut(tool) ? [tool.key] : []))
  const tone = summary.failed > 0 ? "failed" : summary.problems > 0 ? "warning" : undefined
  return (
    <section className="work-group" data-testid="work-group" data-open={single || open} data-single={single || undefined}>
      {!single && (
        <div className="tool-header" data-tone={tone}>
          <button type="button" className="tool-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
            <ChevronRightIcon className="tool-chevron" aria-hidden />
            <StateSlot execution={summary.state.execution} label={summary.state.label} problem={summary.state.problem} />
            <LayersIcon className="tool-icon" aria-hidden />
            <span className="tool-summary">{summary.text}</span>
          </button>
        </div>
      )}
      {shown.length > 0 && (
        <div className="work-group-calls">
          {shown.map((id) => (
            <ToolRow key={id} id={id} />
          ))}
        </div>
      )}
    </section>
  )
})
