import type { SyntheticEvent } from "react"
import { cn } from "cn"
import { BotIcon } from "lucide-react"

import type { OpenTarget } from "@/chat/machine/messages"
import { attentionLabel, sessionAttention, sessionMode } from "@/sessions/organization"
import { useApp } from "@/store"
import { Glyph } from "#web/sessions/session-row"

/** The session that made something, as a chat tab opens it. */
export type OriginTarget = OpenTarget

export const MADE_IN = "Made in"
const UNTITLED = "Untitled session"
const PART_SEPARATOR = ", "

const stop = (event: SyntheticEvent) => event.stopPropagation()

/** The session that made something, opening it in a tab of its own: an icon
 * in a row, the session's title with `labelled`, and what the session does
 * now with `live`. `made` says how it made it. */
export function OriginChip({
  origin,
  made = MADE_IN,
  labelled,
  live,
  testId = "commit-origin",
  className,
}: {
  origin?: OriginTarget
  made?: string
  labelled?: boolean
  live?: boolean
  testId?: string
  className?: string
}) {
  const open = useApp((state) => state.open)
  const pill = useApp((state) => (origin && live ? sessionAttention(state, origin.id) : null))
  const mode = useApp((state) => (origin ? sessionMode(state, origin.id) : "build"))
  const known = useApp((state) => (origin && Object.hasOwn(state.known, origin.id) ? state.known[origin.id]!.title : null))
  if (!origin) return null
  const title = known || origin.title || UNTITLED
  const said = [`${made} ${title}`, pill && attentionLabel(pill, mode)].filter(Boolean).join(PART_SEPARATOR)
  return (
    <button
      type="button"
      title={said}
      aria-label={`Open session ${title}`}
      data-testid={testId}
      data-attention={pill ?? undefined}
      className={cn(
        "flex h-4 min-w-0 shrink-0 items-center gap-1 rounded-full border px-1 text-[11px] leading-none text-muted-foreground hover:bg-accent hover:text-foreground [&_svg]:size-3 [&_svg]:shrink-0",
        labelled && "h-5 max-w-60 shrink px-1.5",
        className
      )}
      onDoubleClick={stop}
      onClick={(event) => {
        stop(event)
        open(origin, "tab")
      }}
    >
      {pill === null ? <BotIcon aria-hidden /> : <Glyph pill={pill} pinned={false} mode={mode} />}
      {labelled && <span className="truncate">{title}</span>}
    </button>
  )
}
