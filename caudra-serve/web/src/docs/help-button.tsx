import type { ComponentProps } from "react"
import { CircleHelpIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DialogClose, DialogTitle } from "#web/components/ui/dialog"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { docsAddress } from "@/docs/address"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"

export type HelpTopic = keyof typeof topics

export function isHelpTopic(topic: string): topic is HelpTopic {
  return Object.hasOwn(topics, topic)
}

/** Where a help button opens the docs: a topic of `topics.json`, or an address such as `configuration#web` that
 * a test already resolves, as a settings table names its docs. */
export type HelpTarget = { topic: HelpTopic; address?: never } | { address: string; topic?: never }

/** Opens the Docs panel at the section about `topic` or at `address`. Other props go to the button, so a sheet's
 * close can wrap it. Without `tooltip` the name shows as a plain title, as in a dialog that focuses the button on
 * opening, where a tooltip would show at once and take the first Escape. */
export function HelpButton({
  topic,
  address,
  label,
  tooltip = true,
  onClick,
  ...props
}: HelpTarget & { label: string; tooltip?: boolean } & ComponentProps<typeof Button>) {
  const { open } = useDocsNavigation()
  const name = `Help with ${label}`
  const button = (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label={name}
      title={tooltip ? undefined : name}
      {...props}
      onClick={(event) => {
        onClick?.(event)
        open(docsAddress(topic === undefined ? address : topics[topic]) ?? undefined)
      }}
    >
      <CircleHelpIcon />
    </Button>
  )
  if (!tooltip) return button
  return (
    <Tooltip>
      <TooltipTrigger asChild>{button}</TooltipTrigger>
      <TooltipContent>{name}</TooltipContent>
    </Tooltip>
  )
}

/** A dialog's title beside its help button, which closes the dialog so the Docs panel it opens is not hidden behind it. */
export function DialogHelpTitle({ children, ...help }: HelpTarget & { children: string }) {
  return (
    <div className="flex items-center gap-1">
      <DialogTitle>{children}</DialogTitle>
      <DialogClose asChild>
        <HelpButton {...help} label={children} tooltip={false} className="size-6 pointer-coarse:size-11" />
      </DialogClose>
    </div>
  )
}
