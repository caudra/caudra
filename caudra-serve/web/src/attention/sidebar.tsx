import { ChevronDownIcon, ChevronRightIcon, CircleAlertIcon, KeyRoundIcon, MessagesSquareIcon, GaugeIcon, InboxIcon, BlocksIcon } from "lucide-react"
import { useId, useLayoutEffect, useRef, useState } from "react"
import { TONES, useAttention, visitGroup } from "#web/attention/context"
import { countText, NEEDS_YOU } from "#web/attention/model"

const GROUP_LIMIT = 3
const ICONS = { session: MessagesSquareIcon, quota: GaugeIcon, login: KeyRoundIcon, review: InboxIcon, app: BlocksIcon }
const TARGET = "flex min-h-7 items-center gap-2 rounded-md px-2 text-left hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11"

export function OverviewButton() {
  const { total, overview, groups } = useAttention()
  if (!total) return null
  const title = `${NEEDS_YOU}: ${total}. ${groups.map(group => group.label).join(", ")}`
  return (
    <button type="button" title={title} aria-label={title} data-testid="needs-you-compact" onClick={() => overview()} className={`${TARGET} relative justify-center px-1 text-xs ${TONES[groups[0]!.priority]}`}>
      <CircleAlertIcon className="size-4" /><span className="font-medium tabular-nums">{countText(total)}</span>
    </button>
  )
}

export function SidebarAttention({ rail }: { rail: boolean }) {
  const view = useAttention()
  const { groups, total, overview } = view
  const [expanded, setExpanded] = useState(true)
  const rowsId = useId()
  const visible = total > 0
  const returnTo = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    if (!visible) returnTo.current?.focus({ preventScroll: true })
  }, [visible])
  if (!visible) return null
  if (rail) return <div className="flex justify-center"><OverviewButton /></div>
  return (
    <section onFocus={event => { returnTo.current = event.currentTarget.nextElementSibling?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]') ?? null }} onBlur={() => { returnTo.current = null }} aria-label={NEEDS_YOU} data-testid="needs-you" className="mx-2 my-1 flex max-h-[32dvh] shrink-0 flex-col border-y py-1 text-xs">
      <div className="flex items-center">
        <button type="button" className={TARGET} aria-label={expanded ? "Collapse Needs you" : "Expand Needs you"} aria-expanded={expanded} aria-controls={rowsId} onClick={() => setExpanded(!expanded)} data-testid="needs-you-toggle">
          <ChevronDownIcon className={`size-3.5 ${expanded ? "" : "-rotate-90"}`} />
        </button>
        <h2 className="flex-1">
          <button type="button" data-testid="needs-you-open" className={`${TARGET} w-full justify-between pl-1 font-semibold`} onClick={() => overview()}>
            {NEEDS_YOU}<span data-testid="needs-you-count" aria-label={`${total} outstanding`} className="rounded-full bg-secondary px-1.5 tabular-nums text-secondary-foreground">{countText(total)}</span>
          </button>
        </h2>
      </div>
      <div id={rowsId} hidden={!expanded} className="min-h-0 overflow-y-auto">
        {groups.slice(0, GROUP_LIMIT).map(group => {
          const Icon = ICONS[group.items[0]!.kind]
          return (
            <button type="button" className={`${TARGET} w-full`} key={group.id} title={group.label} data-testid={`needs-you-group-${group.id}`} onClick={() => visitGroup(view, group)}>
              <Icon className={`size-3.5 shrink-0 ${TONES[group.priority]}`} />
              <span className="truncate">{group.label}</span>
              <ChevronRightIcon className="ml-auto size-3.5 shrink-0 text-muted-foreground" />
            </button>
          )
        })}
        {groups.length > GROUP_LIMIT && <button type="button" className={`${TARGET} w-full text-muted-foreground`} onClick={() => overview()}>Show all</button>}
      </div>
    </section>
  )
}
