import { useState } from "react"
import { SearchIcon } from "lucide-react"

import { Input } from "#web/components/ui/input"
import { PopoverBody } from "#web/components/ui/popover"

export type PickItem = { id: string; label: string; detail?: string }

type PickListProps = {
  /** Names the list and its filter field. */
  label: string
  /** Null while the items load. */
  items: PickItem[] | null
  empty: string
  pick: (id: string) => void
  disabled?: boolean
  popover?: boolean
}

/** A filter field over a list of items to pick one of: every word typed must
 * be in an item's label or detail. Enter picks the first item shown. */
export function PickList({ label, items, empty, pick, disabled, popover = false }: PickListProps) {
  const [query, setQuery] = useState("")
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  const shown = items?.filter(item => words.every(word => `${item.label}\n${item.detail ?? ""}`.toLowerCase().includes(word))) ?? []
  const list = <ul aria-label={label} className={popover ? undefined : "max-h-64 min-h-0 overflow-y-auto"}>
    {items === null ? <li className="px-2 py-1.5 text-sm text-muted-foreground">Loading…</li>
      : shown.length === 0 ? <li className="px-2 py-1.5 text-sm text-muted-foreground">{empty}</li>
      : shown.map(item => <li key={item.id}>
        <button type="button" disabled={disabled} onClick={() => pick(item.id)}
          className="flex min-h-9 w-full flex-col items-start rounded-sm px-2 py-1 text-left text-sm outline-none hover:bg-accent focus-visible:bg-accent disabled:opacity-50 pointer-coarse:min-h-11">
          <span className="w-full truncate">{item.label}</span>
          {item.detail && <span className="w-full truncate text-xs text-muted-foreground">{item.detail}</span>}
        </button>
      </li>)}
  </ul>
  return <div className="flex min-h-0 flex-col gap-2">
    <div className="relative flex shrink-0 items-center">
      <SearchIcon aria-hidden className="pointer-events-none absolute left-2 size-3.5 text-muted-foreground" />
      <Input autoFocus aria-label={`Filter ${label}`} placeholder="Filter" value={query} disabled={disabled} className="h-8 pl-7 text-sm"
        onChange={event => setQuery(event.target.value)}
        onKeyDown={event => {
          if (event.key !== "Enter" || event.nativeEvent.isComposing) return
          event.preventDefault()
          if (shown[0]) pick(shown[0].id)
        }} />
    </div>
    {popover ? <PopoverBody className="max-h-64">{list}</PopoverBody> : list}
  </div>
}
