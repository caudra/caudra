import { useEffect, useId, useState } from "react"
import { cn } from "cn"
import { BanIcon, CheckIcon, ChevronDownIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { AllowDialog } from "#web/spaces/allow-dialog"
import { EVERY_SPACE, treeOrder } from "#web/spaces/switch"
import { ALL_SPACES, type LimitEdit, type SpaceId, type SpaceView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import type { LimitPart } from "@/spaces/refusal"
import { ALLOW, BLOCK, blockedBy, limitWords, spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"

const ALLOWED = "Allowed"
const BLOCKED_HERE = "Blocked here"
/** How far each space stands in from the one around it, in rem. */
const INDENT = 1

function allowedIn(count: number, spaces: number): string {
  if (count === spaces) return "Allowed in every space"
  return count === 0 ? "Blocked in every space" : `Allowed in ${count} of ${spaces} spaces`
}

/** The spaces that may not use `item`, each with the one that blocks it. Null until the server said so. */
function useBlockers(part: LimitPart, item: string): Record<SpaceId, SpaceId> | null {
  const client = useApp((state) => state.spacesClient)
  const revision = useApp((state) => state.spaces?.revision)
  const [read, setRead] = useState<Record<SpaceId, SpaceId> | null>(null)
  useEffect(() => {
    let current = true
    client.blockers(part, [item]).then((blockers) => { if (current) setRead(blockers[item] ?? {}) }, () => {})
    return () => { current = false }
  }, [client, part, item, revision])
  return read
}

/** Which spaces may use a thing of the settings, in one line that unfolds to the spaces. Each space that decides it
 * itself offers to block or to allow it there. Nothing shows while there is only General. */
export function ItemAccess({ part, item }: { part: LimitPart; item: string }) {
  const id = useId()
  const view = useApp(({ spaces }) => (spaces !== null && divided(spaces) ? spaces : null))
  const blockers = useBlockers(part, item)
  const [open, setOpen] = useState(false)
  const [asked, setAsked] = useState<LimitEdit | null>(null)
  if (view === null) return null
  if (blockers === null) return <div className="mt-1 h-6 pointer-coarse:h-11" />
  const spaces = treeOrder(view)
  const about = asked && spaceOf(view, asked.id)
  const row = (space: SpaceView, name: string, indent: number) => {
    const blocker = blockers[space.id] ?? null
    const own = blocker === null || blocker === space.id
    const label = `${blocker === null ? BLOCK : ALLOW}…`
    const Icon = blocker === null ? CheckIcon : BanIcon
    return (
      <li key={space.id} className="grid min-h-8 grid-cols-[minmax(0,1fr)_minmax(0,1fr)_4.5rem] items-center gap-2 pointer-coarse:min-h-11" data-testid="item-access-space" data-space={space.id}>
        <span className="truncate" style={{ paddingInlineStart: `${indent * INDENT}rem` }} title={name}>{name}</span>
        <span className={cn("flex min-w-0 items-center gap-1.5", blocker === null && "text-muted-foreground")}>
          <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="truncate">{blocker === null ? ALLOWED : own ? BLOCKED_HERE : blockedBy(spaceLabel(view, blocker) ?? "")}</span>
        </span>
        {own && (
          <Button
            size="xs"
            variant="outline"
            className="justify-self-end pointer-coarse:min-h-11"
            aria-haspopup="dialog"
            aria-label={`${label} ${name}`}
            onClick={() => setAsked(blocker === null ? { kind: "block", id: space.id, part, item } : { kind: "allow", id: space.id, allowance: { part, item } })}
            data-testid="item-access-change"
          >
            {label}
          </Button>
        )}
      </li>
    )
  }
  return (
    <div className="mt-1 flex min-w-0 flex-col items-start text-xs" data-testid="item-access">
      <Button size="xs" variant="ghost" className="-ml-2 font-normal text-muted-foreground pointer-coarse:min-h-11" aria-expanded={open} aria-controls={`${id}-spaces`} onClick={() => setOpen(!open)} data-testid="item-access-fold">
        <ChevronDownIcon aria-hidden className={cn(!open && "-rotate-90")} />
        {allowedIn(spaces.filter((space) => (blockers[space.id] ?? null) === null).length, spaces.length)}
      </Button>
      {open && (
        <ul id={`${id}-spaces`} className="w-full max-w-md pl-3.5">
          {row(spaceOf(view, ALL_SPACES)!, EVERY_SPACE, 0)}
          {spaces.map((space) => row(space, space.name, space.depth - 1))}
        </ul>
      )}
      {asked && about && <AllowDialog edit={asked} words={limitWords(view, about, asked)} close={() => setAsked(null)} />}
    </div>
  )
}
