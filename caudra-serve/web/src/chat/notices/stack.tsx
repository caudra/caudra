import { BotIcon, ChevronDownIcon, ChevronRightIcon, CircleAlertIcon, CircleCheckIcon, EyeIcon, InfoIcon, LayersIcon, TriangleAlertIcon } from "lucide-react"
import { memo, useContext, useId } from "react"

import { useDensity } from "#web/chat/density"
import { Nest } from "#web/chat/tools/nesting"
import { NOTICES_NOUN, observationParts } from "@/chat/observation"
import type { NoticeGroupRow } from "@/chat/timeline"
import { useOpen } from "@/chat/tools/pins"
import { ServicesContext, useItem } from "@/chat/transcript"
import type { NoticeItem } from "@/chat/types"
import "#web/chat/notices/stack.css"

export const NOTICE_ICONS = { info: InfoIcon, success: CircleCheckIcon, warning: TriangleAlertIcon, error: CircleAlertIcon, autopilot: BotIcon }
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
        {body && <ChevronRightIcon className="chat-observation-chevron" aria-hidden />}
      </summary>
      {body && <p className="whitespace-pre-wrap break-words">{body}</p>}
    </details>
  )
}

const StackedObservation = memo(function StackedObservation({ id }: { id: string }) {
  const item = useItem(id)
  return item?.type === "notice" ? <ObservationRow item={item} /> : null
})

/** A run of quiet notices as a folded stack that says only how many it holds,
 * and opens to each as a card of its own. A run of one is that notice's row. */
export const NoticeStack = memo(function NoticeStack({ row }: { row: NoticeGroupRow }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const density = useDensity(sessionId)
  const [open, setOpen] = useOpen(`${sessionId}:${row.key}`, density === "expanded")
  const itemsId = useId()
  if (row.ids.length === 1) return <StackedObservation id={row.ids[0]} />
  return (
    <section className="notice-stack" data-testid="notice-group" data-open={open} data-layers={Math.min(row.ids.length - 1, MAX_LAYERS)}>
      <button type="button" className="notice-stack-line" aria-expanded={open} aria-controls={open ? itemsId : undefined} onClick={() => setOpen(!open)}>
        <LayersIcon aria-hidden />
        <span className="notice-stack-count">
          {row.ids.length} {NOTICES_NOUN}
        </span>
        <ChevronDownIcon className="notice-stack-chevron" aria-hidden />
      </button>
      {open && (
        <Nest>
          <ul className="notice-stack-items" id={itemsId} role="list">
            {row.ids.map((id) => (
              <li key={id}>
                <StackedObservation id={id} />
              </li>
            ))}
          </ul>
        </Nest>
      )}
    </section>
  )
})
