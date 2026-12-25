import type { ComponentProps } from "react"
import { cn } from "cn"

import { PLACE_SEPARATOR } from "@/projects/api"

/** One line that says `rest` after the name of a space, if there is one. Where both do not fit, each gets half of the
 * line and what the other leaves free, so a long name never hides what comes after it. */
export function SpaceLine({ space, rest, className, ...props }: { space: string | null; rest: string } & ComponentProps<"span">) {
  if (space === null) return <span className={cn("truncate", className)} {...props}>{rest}</span>
  return (
    <span className={cn("grid min-w-0 grid-cols-[minmax(0,max-content)_max-content_minmax(0,max-content)]", className)} {...props}>
      <span className="truncate" title={space}>{space}</span>
      <span className="whitespace-pre">{PLACE_SEPARATOR}</span>
      <span className="truncate">{rest}</span>
    </span>
  )
}
