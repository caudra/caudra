import { useId, useMemo, useState, type KeyboardEvent } from "react"

import { Input } from "#web/components/ui/input"
import { GO_TO_HINT, GO_TO_SLIDE, NO_MATCHING_SLIDE } from "../drawing-words"
import { fuzzyRank } from "./fuzzy"

/** A box to find a slide by number or title among `labels`, each a slide's "N Title": the arrow
 * keys move between the matches, and Enter or a click goes to one. A click outside closes it. */
export function GoTo({ labels, go, close }: { labels: readonly string[]; go: (index: number) => void; close: () => void }) {
  const list = useId()
  const [query, setQuery] = useState("")
  const [highlight, setHighlight] = useState(0)
  const ranked = useMemo(() => fuzzyRank(query, labels), [query, labels])
  const shown = Math.min(highlight, ranked.length - 1)
  const onKeyDown = (event: KeyboardEvent) => {
    event.stopPropagation()
    if (event.nativeEvent.isComposing) return
    const by = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0
    if (by !== 0) setHighlight(Math.max(0, Math.min(ranked.length - 1, shown + by)))
    else if (event.key === "Enter" && shown >= 0) go(ranked[shown]!)
    else return
    event.preventDefault()
  }
  return (
    <div className="absolute inset-0 z-10 flex items-start justify-center bg-black/60 p-4 pt-[15vh]" onClick={(event) => event.target === event.currentTarget && close()}>
      <div role="dialog" aria-label={GO_TO_SLIDE} className="flex max-h-full w-full max-w-md flex-col gap-2 rounded-lg border bg-popover p-2 text-popover-foreground shadow-lg" data-testid="slide-go-to">
        <Input
          autoFocus
          role="combobox"
          aria-label={GO_TO_SLIDE}
          aria-expanded
          aria-controls={list}
          aria-activedescendant={shown >= 0 ? `${list}-${ranked[shown]}` : undefined}
          placeholder={GO_TO_HINT}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value)
            setHighlight(0)
          }}
          onKeyDown={onKeyDown}
        />
        {ranked.length === 0 ? (
          <p className="px-2 py-1 text-sm text-muted-foreground">{NO_MATCHING_SLIDE}</p>
        ) : (
          <ul id={list} role="listbox" aria-label={GO_TO_SLIDE} className="min-h-0 overflow-y-auto text-sm">
            {ranked.map((index, position) => (
              <li
                key={index}
                id={`${list}-${index}`}
                role="option"
                aria-selected={position === shown}
                className="cursor-pointer truncate rounded px-2 py-1 aria-selected:bg-accent aria-selected:text-accent-foreground"
                onPointerMove={() => setHighlight(position)}
                onClick={() => go(index)}
              >
                {labels[index]}
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  )
}
