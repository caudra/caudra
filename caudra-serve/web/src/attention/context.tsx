import { createContext, useContext } from "react"
import { CircleAlertIcon, CircleXIcon, TriangleAlertIcon } from "lucide-react"
import type { Issue } from "@/attention/issues"
import type { QuotaRisk } from "@/attention/quota"
import { attentionIndex, countText, HEADINGS, type Group } from "#web/attention/model"

export const TONES = { waiting: "text-primary", failure: "text-destructive", risk: "text-amber-800 dark:text-amber-400" }
const ICONS = { waiting: CircleAlertIcon, failure: CircleXIcon, risk: TriangleAlertIcon }

type AttentionView = ReturnType<typeof attentionIndex> & {
  risks: QuotaRisk[]
  status: string | null
  overview: (group?: string) => void
  visit: (issue: Issue) => void
  connected: boolean
}

export const AttentionContext = createContext<AttentionView>({
  ...attentionIndex([]), risks: [], status: null, overview: () => {}, visit: () => {}, connected: false,
})

export function useAttention() {
  return useContext(AttentionContext)
}

export function visitGroup(view: AttentionView, group: Group) {
  if (group.items.length === 1) view.visit(group.items[0]!)
  else view.overview(group.id)
}

export function AttentionMark({ path, compact = false }: { path: string; compact?: boolean }) {
  const mark = useAttention().marks.get(path)
  if (!mark) return null
  const Icon = ICONS[mark.priority]
  const description = `${HEADINGS[mark.priority]}: ${mark.total} outstanding${mark.label === countText(mark.total) ? "" : `, ${mark.label}`}`
  return (
    <span data-testid={`attention-${path}`} title={`${description} · ${mark.label}`} className={`inline-flex min-w-0 items-center gap-1 text-xs font-medium tabular-nums ${TONES[mark.priority]}`}>
      <Icon aria-hidden className="size-3.5! shrink-0" />
      <span className="sr-only">{description}</span>
      {!compact && <span aria-hidden className="truncate">{mark.label}</span>}
    </span>
  )
}
