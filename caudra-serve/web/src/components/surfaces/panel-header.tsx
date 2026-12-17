import type { ReactNode } from "react"
import { RefreshCwIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { SheetClose, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"

/** A sheet's title with its help, one line on what it holds, and any actions on the whole sheet. */
export function PanelHeader({ title, topic, description, actions }: { title: string; topic?: HelpTopic; description: ReactNode; actions?: ReactNode }) {
  return (
    <SheetHeader>
      <div className="flex flex-wrap items-center gap-1">
        <SheetTitle className="min-w-0 wrap-anywhere">{title}</SheetTitle>
        {topic && (
          <SheetClose asChild>
            <HelpButton topic={topic} label={title} />
          </SheetClose>
        )}
        {actions && <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2">{actions}</div>}
      </div>
      <SheetDescription>{description}</SheetDescription>
    </SheetHeader>
  )
}

export function ResourceHeader({ description, children }: { description: ReactNode; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-start gap-2">
      <p className="min-w-0 flex-1 basis-64 text-sm text-muted-foreground">{description}</p>
      <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-2 empty:hidden">{children}</div>
    </div>
  )
}

export function RefreshButton({ refresh, busy, testId }: { refresh: () => void; busy?: boolean; testId?: string }) {
  return (
    <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => refresh()} title="Refresh" data-testid={testId}>
      <RefreshCwIcon className={busy ? "animate-spin motion-reduce:animate-none" : undefined} />
      <span className="max-sm:sr-only">Refresh</span>
    </Button>
  )
}
