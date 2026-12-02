import type { ReactNode } from "react"

import { HelpButton, type HelpTarget } from "#web/docs/help-button"

/** A titled part of a details dialog, with a help button when `help` names its docs. */
export function DetailSection({ title, help, children }: { title: string; help?: HelpTarget; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <div className="flex items-center gap-1">
        <h4 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h4>
        {help && <HelpButton {...help} label={title} className="size-6 pointer-coarse:size-11" />}
      </div>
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
