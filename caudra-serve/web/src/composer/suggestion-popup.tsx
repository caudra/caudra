import { useEffect, useId, useState, type KeyboardEvent } from "react"

import type { Suggestion, Trigger } from "@/composer/suggestions"
import "#web/composer/suggestion-popup.css"

export function useSuggestionKeys(trigger: Trigger | null, suggestions: Suggestion[], choose: (item: Suggestion) => void, dismiss: () => void) {
  const listId = useId()
  const [selected, setSelected] = useState(0)
  const activeIndex = Math.min(selected, Math.max(0, suggestions.length - 1))

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (!trigger) return false
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      dismiss()
      return true
    }
    if (!suggestions.length || event.metaKey || event.ctrlKey) return false
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      setSelected((activeIndex + (event.key === "ArrowDown" ? 1 : -1) + suggestions.length) % suggestions.length)
      return true
    }
    if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) {
      event.preventDefault()
      choose(suggestions[activeIndex])
      return true
    }
    return false
  }

  return {
    reset: () => setSelected(0), onKeyDown,
    popup: { listId, activeIndex, suggestions, choose },
    field: {
      "aria-autocomplete": "list" as const,
      "aria-controls": trigger ? listId : undefined,
      "aria-expanded": trigger !== null,
      "aria-activedescendant": trigger && suggestions.length ? `${listId}-${activeIndex}` : undefined
    }
  }
}

export function SuggestionPopup({ kind, listId, activeIndex, suggestions, choose, status, error }: {
  kind: Trigger["kind"]
  listId: string
  activeIndex: number
  suggestions: Suggestion[]
  choose: (item: Suggestion) => void
  status?: string
  error?: string | null
}) {
  useEffect(() => {
    document.getElementById(`${listId}-${activeIndex}`)?.scrollIntoView?.({ block: "nearest" })
  }, [listId, activeIndex])
  return (
    <div className="composer-popup">
      <div className="flex items-center justify-between px-3 py-2 text-xs text-muted-foreground">
        <span>{kind === "command" ? "Commands" : "Files and sessions"}</span>
        <span>Esc to close</span>
      </div>
      <ul id={listId} role="listbox" aria-label={kind === "command" ? "Commands" : "Mentions"}>
        {suggestions.map((item, index) => (
          <li key={item.id} role="presentation">
            {item.group && item.group !== suggestions[index - 1]?.group && (
              <p className="px-3 pt-2 pb-1 text-xs font-medium text-muted-foreground">{item.group}</p>
            )}
            <button
              id={`${listId}-${index}`}
              type="button"
              role="option"
              aria-selected={index === activeIndex}
              className={`flex min-h-11 w-full flex-col px-3 py-2 text-left ${index === activeIndex ? "bg-accent text-accent-foreground" : "hover:bg-accent/50"}`}
              data-keeps-keyboard
              onClick={() => choose(item)}
            >
              <span className="w-full truncate text-sm">{item.label}</span>
              <span className="w-full truncate text-xs text-muted-foreground">{item.detail}</span>
            </button>
          </li>
        ))}
      </ul>
      {status && <p className="px-3 pb-2 text-xs text-muted-foreground" role="status">{status}</p>}
      {!suggestions.length && (
        <p className="px-3 pb-3 text-sm text-muted-foreground">
          {error ?? (kind === "command" ? "No matching commands." : "No matches. You can still type a path or session ID.")}
        </p>
      )}
    </div>
  )
}
