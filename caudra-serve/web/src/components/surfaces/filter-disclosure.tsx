import type { ReactNode } from "react"
import { cn } from "cn"
import { SlidersHorizontalIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"

export const FILTERS = "Filters"
export const RESET_FILTERS = "Reset filters"

/** How a filter trigger names itself, with how many of its filters are on. */
export function filtersLabel(active: number) {
  return active ? `${FILTERS} (${active})` : FILTERS
}

/**
 * A "Filters" button that opens a toolbar's secondary criteria, so the search beside it stays the only thing always shown.
 * Its label folds to the icon and count once the nearest `@container` is narrow, as a split pane can be on a desktop.
 */
export function FilterDisclosure({ active, onReset, children, className, testId }: { active: number; onReset: () => void; children: ReactNode; className?: string; testId?: string }) {
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button variant="ghost" size="xs" aria-label={filtersLabel(active)} className={cn("shrink-0 rounded-sm pointer-coarse:min-h-11 aria-expanded:bg-accent", active > 0 && "text-primary", className)} data-testid={testId}>
          <SlidersHorizontalIcon />
          <span className="hidden @xs:inline">{FILTERS}</span>
          {active > 0 && <span className="tabular-nums">({active})</span>}
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="flex w-64 max-w-[calc(100vw-2rem)] flex-col gap-3 p-3">
        {children}
        <div className="flex justify-end border-t pt-2">
          <Button variant="ghost" size="xs" className="rounded-sm pointer-coarse:min-h-11" disabled={active === 0} onClick={onReset}>{RESET_FILTERS}</Button>
        </div>
      </PopoverContent>
    </Popover>
  )
}

/** A titled group of controls inside a `FilterDisclosure`. */
export function FilterGroup({ title, children }: { title: string; children: ReactNode }) {
  return (
    <fieldset className="flex min-w-0 flex-col gap-1.5">
      <legend className="mb-1.5 text-xs font-medium text-muted-foreground">{title}</legend>
      {children}
    </fieldset>
  )
}
