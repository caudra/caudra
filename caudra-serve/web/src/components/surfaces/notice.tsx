import type { ComponentProps, ReactNode } from "react"
import { cn } from "cn"
import { CircleAlertIcon, ExternalLinkIcon, InfoIcon, TriangleAlertIcon } from "lucide-react"

export const OPENS_IN_NEW_TAB = "Opens in a new tab"

const NOTICE_TONES = {
  danger: { icon: TriangleAlertIcon, box: "border-destructive/30 bg-destructive/5", text: "text-destructive" },
  warning: { icon: CircleAlertIcon, box: "border-amber-500/30 bg-amber-500/5", text: "text-amber-700 dark:text-amber-400" },
  info: { icon: InfoIcon, box: "bg-muted/40", text: "text-muted-foreground" },
} as const

export type NoticeTone = keyof typeof NOTICE_TONES

/** A boxed line of text with an icon for how much it matters, and an `action` at its end, such as a retry. */
export function Notice({ tone, action, children, ...props }: { tone: NoticeTone; action?: ReactNode; children: ReactNode } & ComponentProps<"div">) {
  const { icon: Icon, box, text } = NOTICE_TONES[tone]
  return (
    <div className={cn("flex gap-2 rounded-lg border px-2.5 py-2 text-xs animate-in fade-in-0 slide-in-from-top-1 duration-200 motion-reduce:animate-none", action && "flex-wrap gap-y-1.5", box, text)}>
      <Icon aria-hidden className="mt-px size-3.5 shrink-0" />
      <div className={cn("flex min-w-0 flex-1 flex-col gap-1 break-words", action && "basis-40")} {...props}>{children}</div>
      {action && <div className="ml-auto flex shrink-0 items-center gap-1 self-center">{action}</div>}
    </div>
  )
}

/** A link that opens in a new tab, marked with an icon. */
export function ExternalLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a className="inline-flex items-center gap-1 underline underline-offset-2 hover:no-underline" href={href} target="_blank" rel="noreferrer" title={OPENS_IN_NEW_TAB}>
      {children}
      <ExternalLinkIcon aria-hidden className="size-3 shrink-0" />
    </a>
  )
}
