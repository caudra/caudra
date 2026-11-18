import { ChevronRightIcon, LayersIcon } from "lucide-react"
import { memo, useContext, useMemo } from "react"

import { foldsAway, standsOut, useDensity } from "#web/chat/density"
import { useFoldOutOfSight } from "#web/chat/near"
import { keepFoldInSight, measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import type { GroupRow } from "@/chat/timeline"
import { DecisionChips } from "#web/chat/tools/decisions"
import { StateSlot } from "#web/chat/tools/header"
import { Nest } from "#web/chat/tools/nesting"
import { useOpen } from "#web/chat/tools/pins"
import { ToolRow } from "#web/chat/tools/row"
import { workSummary } from "@/chat/tools/summary"
import { ServicesContext, useTools, useTranscript } from "@/chat/transcript"

/** A run of calls under one sentence, which reads what it says from the calls
 * themselves, so a call that changes redraws the sentence and that call alone.
 * It shows its calls while any runs or its turn does, and stays open until
 * the session's density folds that turn's work and it is out of view;
 * folded, it still shows the calls `standsOut` picks. A run of one draws the
 * same shape without its sentence, so its call keeps its node when a second
 * joins and moves under the sentence, one level deeper. */
export const WorkGroup = memo(function WorkGroup({ row }: { row: GroupRow }) {
  const services = useContext(ServicesContext)
  const { sessionId = "" } = services
  const tools = useTools(row.ids)
  const summary = useMemo(() => workSummary(tools), [tools])
  const density = useDensity(sessionId)
  const running = useTranscript((transcript) => transcript.turns.byId[row.turn]?.state === "running")
  const away = useFoldOutOfSight(useTranscript((transcript) => foldsAway(transcript.turns, row.turn, density)))
  const [open, setOpen] = useOpen(`${sessionId}:${row.key}`, density === "expanded" || summary.open > 0 || running, away.folded)
  const single = row.ids.length === 1
  const childServices = useMemo(() => single || open ? services : { ...services, showDecisions: false }, [single, open, services])
  const shown = single || open ? row.ids : tools.flatMap((tool) => (standsOut(tool.call) ? [tool.key] : []))
  const tone = summary.failed > 0 ? "failed" : summary.problems > 0 ? "warning" : undefined
  return (
    <section ref={away.ref} className={single ? "work-group" : `work-group ${STICKY_SCOPE}`} data-testid="work-group" data-open={single || open} data-single={single || undefined}>
      {!single && (
        <div ref={measureHeader} className={`tool-header ${STICKY_HEADER}`} data-tone={tone}>
          <button
            type="button"
            className="tool-toggle"
            aria-expanded={open}
            onClick={(event) => {
              if (open) keepFoldInSight(event.currentTarget)
              setOpen(!open)
            }}
          >
            <ChevronRightIcon className="tool-chevron" aria-hidden />
            <StateSlot execution={summary.state.execution} label={summary.state.label} problem={summary.state.problem} abandoned={summary.state.abandoned} />
            <LayersIcon className="tool-icon" aria-hidden />
            <span className="tool-summary">{summary.text}</span>
          </button>
          {!open && <DecisionChips warnings decisions={tools.flatMap(tool => tool.decisions?.filter(d => d.state === "settled" && d.tone === "loud") ?? [])} />}
        </div>
      )}
      <Nest when={!single}>
        {shown.length > 0 && (
          <div className="work-group-calls">
            <ServicesContext value={childServices}>{shown.map((id) => (
              <ToolRow key={id} id={id} />
            ))}</ServicesContext>
          </div>
        )}
      </Nest>
    </section>
  )
})
