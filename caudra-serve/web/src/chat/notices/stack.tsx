import { BotIcon, ChevronDownIcon, CircleAlertIcon, CircleCheckIcon, EyeIcon, InfoIcon, LayersIcon, TriangleAlertIcon } from "lucide-react"
import { memo, useContext, useMemo } from "react"

import { useDensity } from "#web/chat/density"
import { Nest } from "#web/chat/tools/nesting"
import { noticeStackSummary, observationParts } from "@/chat/observation"
import type { NoticeGroupRow } from "@/chat/timeline"
import { useOpen } from "@/chat/tools/pins"
import { ServicesContext, useItem, useTranscript } from "@/chat/transcript"
import type { NoticeItem } from "@/chat/types"
import "#web/chat/notices/stack.css"

export const NOTICE_ICONS = { info: InfoIcon, success: CircleCheckIcon, warning: TriangleAlertIcon, error: CircleAlertIcon, autopilot: BotIcon }
const TITLE_BREAK = "\n"
export const SEPARATOR = "·"
/** How many layers peek out under a folded stack at most. */
const MAX_LAYERS = 2

export function ObservationRow({ item }: { item: NoticeItem }) {
  const { title, body } = observationParts(item.text)
  const Icon = item.tone && item.tone !== "info" ? NOTICE_ICONS[item.tone] : EyeIcon
  return (
    <details className="chat-notice chat-observation" data-testid="notice" data-observation data-tone={item.tone}>
      <summary>
        <Icon aria-hidden />
        <span className="min-w-0 flex-1 truncate">{title}</span>
      </summary>
      {body && <p className="whitespace-pre-wrap break-words">{body}</p>}
    </details>
  )
}

const StackedObservation = memo(function StackedObservation({ id }: { id: string }) {
  const item = useItem(id)
  return item?.type === "notice" ? <ObservationRow item={item} /> : null
})

/** A run of quiet notices as one card with the rest stacked under it, which
 * opens to each. The line reads the notices' titles alone, so a body that
 * changes redraws only its own row. A run of one is that notice's row. */
export const NoticeStack = memo(function NoticeStack({ row }: { row: NoticeGroupRow }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const density = useDensity(sessionId)
  const [open, setOpen] = useOpen(`${sessionId}:${row.key}`, density === "expanded")
  const joined = useTranscript((transcript) =>
    row.ids
      .map((id) => {
        const item = transcript.entities[id]
        return item?.type === "notice" ? observationParts(item.text).title : ""
      })
      .join(TITLE_BREAK)
  )
  const summary = useMemo(() => noticeStackSummary(joined.split(TITLE_BREAK)), [joined])
  if (row.ids.length === 1) return <StackedObservation id={row.ids[0]} />
  return (
    <section className="notice-stack" data-testid="notice-group" data-open={open} data-layers={Math.min(row.ids.length - 1, MAX_LAYERS)}>
      <button type="button" className="notice-stack-line" aria-expanded={open} onClick={() => setOpen(!open)}>
        <LayersIcon aria-hidden />
        <span className="notice-stack-count">{summary.count}</span>
        <span className="notice-stack-separator">{SEPARATOR}</span>
        <span className="notice-stack-titles">{summary.titles}</span>
        {summary.more > 0 && <span className="notice-stack-more">+{summary.more}</span>}
        <ChevronDownIcon className="notice-stack-chevron" aria-hidden />
      </button>
      {open && (
        <Nest>
          <div className="notice-stack-items">
            {row.ids.map((id) => (
              <StackedObservation key={id} id={id} />
            ))}
          </div>
        </Nest>
      )}
    </section>
  )
})
