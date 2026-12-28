import type { ReactNode } from "react"

import { Stepper, type Browse } from "./stepper"

/** The top row of a view of one artifact: `lead`, its `title` over its `heading`, the place in
 * `browse`, and `children` at the end. Where it is narrow, the heading and place take a second row. */
export function MediaBar({ lead, title, heading, browse, children }: { lead?: ReactNode; title: ReactNode; heading?: ReactNode; browse?: Browse | null; children: ReactNode }) {
  return (
    <div className="media-toolbar @container/artifact shrink-0">
      <div className="media-bar">
        {lead && <div className="[grid-area:lead]">{lead}</div>}
        <div className="min-w-0 px-1 [grid-area:title]">{title}</div>
        {heading && <div className="min-w-0 px-1 [grid-area:heading]">{heading}</div>}
        {browse && browse.count > 1 && <div className="justify-self-end [grid-area:place]"><Stepper browse={browse} /></div>}
        <div className="flex [grid-area:actions]">{children}</div>
      </div>
    </div>
  )
}
