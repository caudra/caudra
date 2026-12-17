import { Fragment, useId, useRef, useState, type ReactNode } from "react"

import type { CountFact } from "@/chat/count-facts"
import { Popover, PopoverAnchor, PopoverContent } from "#web/components/ui/popover"
import { cn } from "#web/lib/utils"
import { useHover } from "#web/hooks/use-hover"
import "#web/status/strip.css"

/** Keeps the details clear of the screen's edges on a phone. */
export const EDGE_PX = 8

function focusPanel(panel: HTMLDivElement | null) {
  panel?.focus({ preventScroll: true })
}

/** Facts as names and exact figures, a pair to a line. */
export function FactList({ facts }: { facts: readonly CountFact[] }) {
  return (
    <dl className="status-details">
      {facts.map(({ label, value }) => (
        <Fragment key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </Fragment>
      ))}
    </dl>
  )
}

/** A short count whose exact figures show above it while a mouse rests on it,
 * and stay after a click or tap. A second click or tap, Escape, or a press
 * elsewhere takes them back. `title` says what the figures count, and
 * `label` names the button where its short count alone would not. */
export function CountDetails({
  title,
  facts,
  className,
  testId,
  label,
  additional,
  children,
}: {
  title: string
  facts: readonly CountFact[]
  className?: string
  testId?: string
  label?: string
  additional?: ReactNode
  children: ReactNode
}) {
  const hover = useHover()
  const [pressed, setPressed] = useState(false)
  const anchor = useRef<HTMLButtonElement>(null)
  const interactive = pressed && !!additional
  const details = useId()
  const open = hover.hovered || pressed
  const close = () => {
    hover.cancel()
    setPressed(false)
  }
  return (
    <Popover open={open} onOpenChange={(next) => !next && close()}>
      <PopoverAnchor asChild>
        <button
          ref={anchor}
          type="button"
          className={cn("count-details", className)}
          data-testid={testId}
          aria-label={label}
          aria-haspopup="dialog"
          aria-expanded={open}
          aria-controls={open ? details : undefined}
          {...hover.events}
          onClick={() => (pressed ? close() : setPressed(true))}
        >
          {children}
        </button>
      </PopoverAnchor>
      <PopoverContent
        ref={interactive ? focusPanel : undefined}
        id={details}
        aria-label={title}
        side="top"
        align="start"
        collisionPadding={EDGE_PX}
        className={interactive ? "w-[min(60rem,var(--radix-popover-content-available-width))] overflow-y-auto overscroll-contain p-3 text-xs" : "w-60 p-3 text-xs"}
        data-testid={testId && `${testId}-details`}
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => event.preventDefault()}
        onEscapeKeyDown={() => interactive && anchor.current?.focus({ preventScroll: true })}
        onInteractOutside={(event) => anchor.current?.contains(event.target as Node) && event.preventDefault()}
      >
        <p className="mb-2 font-medium">{title}</p>
        {facts.length > 0 && <FactList facts={facts} />}
        {interactive && additional}
      </PopoverContent>
    </Popover>
  )
}
