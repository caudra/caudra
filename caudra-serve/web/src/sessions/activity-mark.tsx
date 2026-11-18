import { BotIcon } from "lucide-react"

import { ATTENTION_LABELS, type Activity } from "@/sessions/organization"
import { Glyph } from "#web/sessions/session-row"
import { shellsLabel, subagentsLabel } from "#web/status/session-status"

const PART_SEPARATOR = ", "

/** What `activity` says in words: its mark and how many sessions share it,
 * then what they run. */
export function activityLabel({ pill, count, subagents, shells }: Activity): string {
  return [
    pill && (count > 1 ? `${ATTENTION_LABELS[pill]}${PART_SEPARATOR}${count} sessions` : ATTENTION_LABELS[pill]),
    subagents > 0 && subagentsLabel(subagents),
    shells > 0 && shellsLabel(shells),
  ]
    .filter(Boolean)
    .join(PART_SEPARATOR)
}

/** The status icon of many sessions with how many share it, their subagent
 * count, and a dot while they run shell commands, as `prefix` and the
 * words say them. */
export function ActivityMark({ activity, prefix = "" }: { activity: Activity; prefix?: string }) {
  const label = activityLabel(activity)
  if (label === "") return null
  const { pill, count, subagents, shells } = activity
  return (
    <span
      className="flex shrink-0 items-center gap-1 text-xs font-normal text-muted-foreground tabular-nums [&_svg]:size-3!"
      title={`${prefix}${label}`}
      data-testid="activity"
      data-attention={pill ?? undefined}
      data-count={count || undefined}
      data-subagents={subagents || undefined}
      data-shells={shells || undefined}
    >
      {pill !== null && (
        <span aria-hidden className="flex items-center gap-0.5">
          <Glyph pill={pill} pinned={false} />
          {count > 1 && count}
        </span>
      )}
      {subagents > 0 && (
        <span aria-hidden className="flex items-center gap-0.5">
          <BotIcon />
          {subagents}
        </span>
      )}
      {shells > 0 && <span aria-hidden className="size-1.5 rounded-full bg-muted-foreground" data-testid="activity-shells" />}
      <span className="sr-only">{`${prefix}${label}`}</span>
    </span>
  )
}
