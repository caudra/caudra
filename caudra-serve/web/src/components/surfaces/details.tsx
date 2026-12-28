import type { ReactNode } from "react"
import { cn } from "cn"

import { Sticky } from "#web/components/surfaces/sticky"
import { HelpButton, type HelpTarget } from "#web/docs/help-button"

/** A titled part of a details dialog, with a help button when `help` names its docs. `sticky` keeps the title of a long
 * part in sight in a dialog or sheet. */
export function DetailSection({ title, help, sticky = false, children }: { title: string; help?: HelpTarget; sticky?: boolean; children: ReactNode }) {
  const Header = sticky ? Sticky : "div"
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <Header className={cn("flex items-center gap-1", sticky && "-mx-4 -mt-1 -mb-1.25 px-4 py-1")}>
        <h4 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h4>
        {help && <HelpButton {...help} label={title} className="size-6 pointer-coarse:size-11" />}
      </Header>
      {children}
    </section>
  )
}

/** Names beside their values, for `DetailRow`s. */
export function DetailList({ children, testId }: { children: ReactNode; testId?: string }) {
  return <dl className="grid grid-cols-[auto_1fr] items-baseline gap-x-4 gap-y-1 text-xs" data-testid={testId}>{children}</dl>
}

export function DetailRow({ name, children, testId }: { name: string; children: ReactNode; testId?: string }) {
  return (
    <>
      <dt className="text-muted-foreground">{name}</dt>
      <dd className="min-w-0 break-words" data-testid={testId}>{children}</dd>
    </>
  )
}
