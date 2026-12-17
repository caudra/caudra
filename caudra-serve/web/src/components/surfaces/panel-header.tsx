import type { ReactNode } from "react"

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
        {actions && <div className="ml-auto flex min-w-0 flex-wrap items-center gap-1">{actions}</div>}
      </div>
      <SheetDescription>{description}</SheetDescription>
    </SheetHeader>
  )
}
