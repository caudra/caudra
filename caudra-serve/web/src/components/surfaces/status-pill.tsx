import type { ComponentProps } from "react"
import { cn } from "cn"
import type { LucideIcon } from "lucide-react"

import { Badge } from "#web/components/ui/badge"

const TONES = {
  muted: "",
  busy: "border-primary/20 bg-primary/10 text-primary",
  ok: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400",
  warn: "border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-400",
  error: "",
} as const
const SIZES = { sm: "gap-1", md: "h-6 gap-1.5 px-2.5" } as const

const STATE_TONES: Record<string, PillTone> = {
  running: "busy",
  active: "busy",
  cancelling: "busy",
  working: "busy",
  starting: "busy",
  queued: "busy",
  pending: "busy",
  completed: "ok",
  complete: "ok",
  done: "ok",
  succeeded: "ok",
  paused: "warn",
  waiting: "warn",
  blocked: "warn",
  held: "warn",
  interrupted: "warn",
  failed: "error",
  error: "error",
}

export type PillTone = keyof typeof TONES

/** The tone for a run's or a task's state word, such as `running` or `failed`; anything else is muted. */
export function stateTone(state: string): PillTone {
  return STATE_TONES[state.toLowerCase()] ?? "muted"
}

/** A green dot whose halo pulses, for something live right now. */
export function LiveDot() {
  return (
    <span aria-hidden className="relative flex size-2">
      <span className="absolute inline-flex size-full animate-ping rounded-full bg-emerald-500 opacity-60 motion-reduce:hidden" />
      <span className="relative inline-flex size-2 rounded-full bg-emerald-500" />
    </span>
  )
}

/** A short status tinted by its tone, led by an icon or, when `live`, a pulsing dot. The label fades in as it changes, unless it ticks, as a countdown does. */
export function StatusPill({
  tone = "muted",
  size = "md",
  icon: Icon,
  label,
  live = false,
  spin = false,
  ticks = false,
  className,
  ...props
}: { tone?: PillTone; size?: keyof typeof SIZES; icon?: LucideIcon; label: string; live?: boolean; spin?: boolean; ticks?: boolean } & ComponentProps<typeof Badge>) {
  return (
    <Badge
      variant={tone === "error" ? "destructive" : "secondary"}
      className={cn("transition-colors duration-300", SIZES[size], TONES[tone], className)}
      {...props}
    >
      {live ? <LiveDot /> : Icon && <Icon aria-hidden className={cn(spin && "animate-spin motion-reduce:animate-none")} />}
      {ticks ? <span className="tabular-nums">{label}</span> : <span key={label} className="animate-in fade-in-0 duration-200 motion-reduce:animate-none">{label}</span>}
    </Badge>
  )
}
