import type { SyntheticEvent } from "react"
import { cn } from "cn"
import { BotIcon } from "lucide-react"

import type { OpenTarget } from "@/chat/machine/messages"
import { useApp } from "@/store"
import type { workbenchClient } from "../../client"
import type { CommitOrigin } from "../../schema"

/** The session that made a commit, as a chat tab opens it. */
export type OriginTarget = OpenTarget

const UNTITLED = "Untitled session"

/** `origin` on the machine `client` reads its repository from. */
export function originTarget({ session, title, cwd }: CommitOrigin, { node, instance }: Pick<ReturnType<typeof workbenchClient>, "node" | "instance">): OriginTarget {
  return { id: session, title, cwd, ...node ? { node } : {}, ...instance ? { instance } : {} }
}

const stop = (event: SyntheticEvent) => event.stopPropagation()

/** The session that made a commit, opening it in a tab of its own: an icon
 * in a row, and the session's title with `labelled`. */
export function OriginChip({ origin, labelled, className }: { origin?: OriginTarget; labelled?: boolean; className?: string }) {
  const open = useApp(state => state.open)
  if (!origin) return null
  const title = origin.title || UNTITLED
  return <button type="button" title={`Made in ${title}`} aria-label={`Open session ${title}`} data-testid="commit-origin"
    className={cn("flex h-4 min-w-0 shrink-0 items-center gap-1 rounded-full border px-1 text-[11px] leading-none text-muted-foreground hover:bg-accent hover:text-foreground", labelled && "h-5 max-w-60 shrink px-1.5", className)}
    onDoubleClick={stop} onClick={event => { stop(event); open(origin, "tab") }}>
    <BotIcon aria-hidden className="size-3 shrink-0" />
    {labelled && <span className="truncate">{title}</span>}
  </button>
}
