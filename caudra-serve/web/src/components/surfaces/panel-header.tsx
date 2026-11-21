import type { ReactNode } from "react"

import { SheetClose, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"

/** A sheet's title with its help, one line on what it holds, and any actions on the whole sheet. */
export function PanelHeader({ title, topic, description, actions }: { title: string; topic?: HelpTopic; description: ReactNode; actions?: ReactNode }) {
  return (
    <SheetHeader>
      <div className="flex items-center gap-1">
        <SheetTitle>{title}</SheetTitle>
        {topic && (
          <SheetClose asChild>
            <HelpButton topic={topic} label={title} />
          </SheetClose>
        )}
        {actions && <div className="ml-auto flex items-center gap-1">{actions}</div>}
      </div>
      <SheetDescription>{description}</SheetDescription>
    </SheetHeader>
  )
}
