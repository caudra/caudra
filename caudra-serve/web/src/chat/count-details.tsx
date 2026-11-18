import { Fragment, useId, useRef, useState, type ReactNode } from "react"

import type { CountFact } from "@/chat/count-facts"
import { Popover, PopoverAnchor, PopoverContent } from "#web/components/ui/popover"
import { cn } from "#web/lib/utils"
import "#web/status/strip.css"

const MOUSE = "mouse"
/** Keeps the details clear of the screen's edges on a phone. */
export const EDGE_PX = 8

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
  children,
}: {
  title: string
  facts: readonly CountFact[]
  className?: string
  testId?: string
  label?: string
  children: ReactNode
}) {
  const [hovered, setHovered] = useState(false)
  const [pressed, setPressed] = useState(false)
  const anchor = useRef<HTMLButtonElement>(null)
  const details = useId()
  const open = hovered || pressed
  const close = () => {
    setHovered(false)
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
          onPointerEnter={(event) => event.pointerType === MOUSE && setHovered(true)}
          onPointerLeave={(event) => event.pointerType === MOUSE && setHovered(false)}
          onClick={() => (pressed ? close() : setPressed(true))}
        >
          {children}
        </button>
      </PopoverAnchor>
      <PopoverContent
        id={details}
        side="top"
        align="start"
        collisionPadding={EDGE_PX}
        className="w-60 p-3 text-xs"
        data-testid={testId && `${testId}-details`}
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => event.preventDefault()}
        onInteractOutside={(event) => anchor.current?.contains(event.target as Node) && event.preventDefault()}
      >
        <p className="mb-2 font-medium">{title}</p>
        <FactList facts={facts} />
      </PopoverContent>
    </Popover>
  )
}
