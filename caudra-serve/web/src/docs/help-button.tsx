import type { ComponentProps } from "react"
import { CircleHelpIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { docsAddress } from "@/docs/address"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"

export type HelpTopic = keyof typeof topics

export function isHelpTopic(topic: string): topic is HelpTopic {
  return Object.hasOwn(topics, topic)
}

/** Opens the Docs panel at the section about `topic`. Other props go to the
 * button, so a sheet's close can wrap it. */
export function HelpButton({
  topic,
  label,
  onClick,
  ...props
}: { topic: HelpTopic; label: string } & ComponentProps<typeof Button>) {
  const { open } = useDocsNavigation()
  const name = `Help with ${label}`
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={name}
          {...props}
          onClick={(event) => {
            onClick?.(event)
            open(docsAddress(topics[topic]) ?? undefined)
          }}
        >
          <CircleHelpIcon />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{name}</TooltipContent>
    </Tooltip>
  )
}
