import { useEffect, useId, useState } from "react"
import { cn } from "cn"
import { BanIcon, CheckIcon, ChevronDownIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { LoadFailed } from "#web/spaces/parts"
import { treeOrder } from "#web/spaces/switch"
import { ALL_SPACES, type Blockers, type LimitEdit, type SpaceView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import type { LimitPart } from "@/spaces/refusal"
import { ACCESS_FAILED, ALLOW, ALLOWED, allowedIn, BLOCK, BLOCKED_HERE, blockedBy, limitWords, spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"
import { SignedOut } from "@/store/shell"

/** Read the whole list once per revision. A new reading of quotas or spending does not change who has access. */
export function useItemAccess(part: LimitPart, items: string[]) {
  const client = useApp((state) => state.spacesClient)
  const view = useApp(({ spaces }) => (spaces && divided(spaces) ? spaces : null))
  const revision = view?.revision
  const checkSignIn = useApp((state) => state.refresh)
  const ask = useApp((state) => state.askAboutLimit)
  const [attempt, setAttempt] = useState(0)
  const [read, setRead] = useState<{ query: string; revision: number; blocked: Blockers | null } | null>(null)
  const query = view && items.length ? JSON.stringify({ part, items: [...new Set(items)], attempt }) : null
  useEffect(() => {
    if (query === null || revision === undefined) {
      setRead(null)
      return
    }
    let current = true
    queueMicrotask(() => {
      if (!current) return
      const request = JSON.parse(query) as { part: LimitPart; items: string[] }
      client.blockers(request.part, request.items).then(
        (blocked) => { if (current) setRead({ query, revision, blocked }) },
        (error: unknown) => {
          if (!current) return
          if (error instanceof SignedOut) void checkSignIn()
          setRead({ query, revision, blocked: null })
        },
      )
    })
    return () => { current = false }
  }, [client, query, revision, checkSignIn])
  // Keep the dialog's opener mounted while the list catches up after a save.
  const blocked = read?.query === query ? read.blocked : undefined
  const pending = read?.revision !== revision || blocked === undefined
  const retry = !pending && blocked === null ? () => setAttempt(attempt + 1) : null
  return { view, part, ask, blocked, pending, retry }
}

export type AccessList = ReturnType<typeof useItemAccess>

export function AccessFailure({ lists }: { lists: AccessList[] }) {
  if (!lists.some((list) => list.retry)) return null
  return <LoadFailed retry={() => lists.forEach((list) => list.retry?.())}>{ACCESS_FAILED}</LoadFailed>
}

/** Which spaces may use a thing of the settings, in one line that unfolds to the spaces. Each space that decides it
 * itself offers to block or to allow it there. Nothing shows while there is only General. */
export function ItemAccess({ access, item }: { access: AccessList; item: string }) {
  const id = useId()
  const { view, blocked, part, ask, pending } = access
  const [open, setOpen] = useState(false)
  if (view === null) return null
  if (!blocked) return <div className="mt-1 h-6 pointer-coarse:h-11" aria-busy={pending} />
  const blockers = blocked[item]
  const allowed = view.spaces.filter(({ id }) => id !== ALL_SPACES && !blockers?.[id]).length
  const summary = allowedIn(allowed, view.spaces.length - 1)
  const baseline = open && spaceOf(view, ALL_SPACES)
  const row = (space: SpaceView) => {
    const blocker = blockers?.[space.id] ?? null
    const own = blocker === null || blocker === space.id
    const label = `${blocker === null ? BLOCK : ALLOW}…`
    const Icon = blocker === null ? CheckIcon : BanIcon
    const change = () => {
      const edit: LimitEdit = blocker === null ? { kind: "block", id: space.id, part, item } : { kind: "allow", id: space.id, allowance: { part, item } }
      ask({ edit, words: limitWords(view, space, edit) })
    }
    return (
      <li key={space.id} className="grid min-h-8 grid-cols-[minmax(0,1fr)_minmax(0,1fr)_4.5rem] items-center gap-2 pointer-coarse:min-h-11" data-testid="item-access-space" data-space={space.id}>
        <span className="wrap-anywhere" style={{ paddingInlineStart: `min(${Math.max(0, space.depth - 1)}rem, 35%)` }} title={space.path}>{space.name}</span>
        <span className={cn("flex min-w-0 items-center gap-1.5", blocker === null && "text-muted-foreground")}>
          <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="wrap-anywhere">{blocker === null ? ALLOWED : own ? BLOCKED_HERE : blockedBy(spaceLabel(view, blocker) ?? "")}</span>
        </span>
        {own && view.managed_by === null && (
          <Button
            size="xs"
            variant="outline"
            className="justify-self-end pointer-coarse:min-h-11"
            aria-haspopup="dialog"
            aria-label={`${label} ${space.path}`}
            aria-disabled={pending}
            onClick={pending ? undefined : change}
            data-testid="item-access-change"
          >
            {label}
          </Button>
        )}
      </li>
    )
  }
  return (
    <div className="mt-1 flex min-w-0 flex-col items-start text-xs aria-busy:opacity-60" aria-busy={pending} data-testid="item-access">
      <Button size="xs" variant="ghost" className="-ml-2 max-w-full font-normal text-muted-foreground pointer-coarse:min-h-11" aria-label={`${summary}: ${item}`} aria-expanded={open} aria-controls={open ? id : undefined} onClick={() => setOpen(!open)} data-testid="item-access-fold">
        <ChevronDownIcon aria-hidden className={cn(!open && "-rotate-90")} />
        {summary}
      </Button>
      {open && (
        <ul id={id} className="w-full max-w-md pl-3.5 pointer-coarse:space-y-1">
          {baseline && row(baseline)}
          {treeOrder(view).map(row)}
        </ul>
      )}
    </div>
  )
}
