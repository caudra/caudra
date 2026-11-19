import { ChevronRightIcon } from "lucide-react"
import { createContext, useContext, useState, type ReactNode } from "react"

import type { ToolOutput } from "@/acp/structured"
import { BoundedText } from "#web/chat/show-more"
import { keepFoldInSight, measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { Nest } from "#web/chat/tools/nesting"
import { Button } from "#web/components/ui/button"

type Keys<T> = T extends unknown ? keyof T : never
export type OutputKind = Keys<ToolOutput>
export type OutputOf<K extends OutputKind> = K extends unknown ? Extract<ToolOutput, Record<K, unknown>>[K] : never

/** What every body is drawn with: its output's value, how deep it sits under
 * other calls, the key its nested rows keep their pins under, and the input of
 * the call that made it, where one is known. */
export interface BodyProps<V> {
  value: V
  depth: number
  scope: string
  input?: unknown
}

/** Past this many calls inside calls, a body names the depth instead of drawing it. */
export const MAX_NESTING = 8
export const PAGE_ENTRIES = 50
const TEXT_STYLE = "tool-text"
const KIB = 1024
const MIB = KIB * KIB

/** Set around a call's output while it is still being written, which the server is not asked to
 * diff yet. */
export const LiveOutput = createContext(false)

/** Set around the output of a call whose change did not land: it failed, was
 * stopped or denied, or ended with only the preview of what it would write. */
export const NotApplied = createContext(false)

/** Whether the header over a body already says how its command exited, as
 * every header does but the one over an output loaded later. */
export const ExitInHeader = createContext(true)

export function byteSize(bytes: number): string {
  if (bytes < KIB) return `${bytes} bytes`
  if (bytes < MIB) return `${Math.ceil(bytes / KIB).toLocaleString()} KiB`
  return `${(bytes / MIB).toFixed(1)} MiB`
}

export function kindOf(output: ToolOutput): OutputKind {
  return Object.keys(output)[0] as OutputKind
}

export function Text({ text }: { text: string }) {
  return <BoundedText text={text} className={TEXT_STYLE} live={useContext(LiveOutput)} />
}

export function Caption({ children }: { children: ReactNode }) {
  return <p className="tool-caption">{children}</p>
}

/** A line that opens to what it holds, one level deeper, on a tint rather than in a box. */
export function Details({ title, children, open = false }: { title: ReactNode; children: ReactNode; open?: boolean }) {
  const [expanded, setExpanded] = useState(open)
  return (
    <details
      open={expanded}
      onToggle={(event) => {
        const { open } = event.currentTarget
        if (!open) keepFoldInSight(event.currentTarget)
        setExpanded(open)
      }}
      className={`tool-details ${STICKY_SCOPE}`}
    >
      <summary ref={measureHeader} className={STICKY_HEADER}>
        <ChevronRightIcon className="tool-chevron" aria-hidden />
        {title}
      </summary>
      {expanded && (
        <Nest>
          <div className="tool-details-body">{children}</div>
        </Nest>
      )}
    </details>
  )
}

/** `entries` a page at a time, inside the list element `list` when one is
 * named, so the offer of more never sits in the list itself. */
export function Entries<T>({
  entries,
  list: List,
  className,
  children,
}: {
  entries: readonly T[]
  list?: "ul" | "ol" | "dl"
  className?: string
  children: (entry: T, index: number) => ReactNode
}) {
  const [limit, setLimit] = useState(PAGE_ENTRIES)
  const shown = entries.slice(0, limit).map(children)
  return (
    <>
      {List === undefined ? shown : <List className={className}>{shown}</List>}
      {entries.length > limit && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => setLimit(limit + PAGE_ENTRIES)}>
          Show more · {entries.length - limit} remaining
        </Button>
      )}
    </>
  )
}
