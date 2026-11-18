import { useEffect, useId, useRef, useState, type ReactNode } from "react"

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"

export const NO_MATCHES = "Nothing matches."

export interface PickerItem {
  key: string
  label: string
  icon?: ReactNode
  /** Shown beside the label: why it is disabled, or where it opens. */
  note?: string | null
  disabled?: boolean
  testId?: string
  pick: () => void
}

/** A dialog that filters `items` by what is typed and picks one with the
 * arrow keys and Enter, or a click. Backspace in the empty field runs `back`. */
export function ListPicker({ title, description, label, items, close, back }: {
  title: string
  description: string
  /** What the filter field asks for. */
  label: string
  items: PickerItem[]
  close: () => void
  back?: () => void
}) {
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  const list = useRef<HTMLDivElement>(null)
  const filter = useRef<HTMLInputElement>(null)
  const prefix = useId()
  const shown = items.filter((item) => item.label.toLowerCase().includes(query.trim().toLowerCase()))
  const enabled = shown.flatMap((item, index) => (item.disabled ? [] : [index]))
  const selected = enabled.includes(selection) ? selection : (enabled[0] ?? -1)
  const optionId = (index: number) => `${prefix}-${index}`
  const step = (direction: 1 | -1) => {
    const at = enabled.indexOf(selected)
    const next = enabled[Math.max(0, Math.min(enabled.length - 1, at + direction))]
    if (next !== undefined) setSelection(next)
  }
  const choose = (item: PickerItem | undefined) => {
    if (item === undefined || item.disabled) return
    item.pick()
  }
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" })
  }, [selected])
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-md" onKeyDown={(event) => {
        if (event.nativeEvent.isComposing || (event.target !== filter.current && event.target !== event.currentTarget)) return
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault()
          step(event.key === "ArrowDown" ? 1 : -1)
        } else if (event.key === "Enter") {
          event.preventDefault()
          choose(shown[selected])
        } else if (event.key === "Backspace" && query === "" && back) {
          event.preventDefault()
          back()
        }
      }}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <Input
          ref={filter}
          autoFocus
          role="combobox"
          aria-expanded
          aria-controls={`${prefix}-list`}
          aria-activedescendant={selected < 0 ? undefined : optionId(selected)}
          aria-autocomplete="list"
          aria-label={label}
          placeholder={label}
          value={query}
          autoCapitalize="none"
          autoCorrect="off" autoComplete="off"
          spellCheck={false}
          onChange={(event) => setQuery(event.target.value)}
        />
        <div ref={list} id={`${prefix}-list`} role="listbox" aria-label={title} className="min-h-0 flex-1 overflow-auto overscroll-contain">
          {shown.map((item, index) => (
            <button
              type="button"
              role="option"
              id={optionId(index)}
              key={item.key}
              aria-selected={index === selected}
              aria-disabled={item.disabled || undefined}
              disabled={item.disabled}
              tabIndex={-1}
              data-testid={item.testId}
              className="flex min-h-11 w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm aria-selected:bg-accent disabled:opacity-50 [&_svg]:size-4 [&_svg]:shrink-0"
              onPointerMove={() => !item.disabled && setSelection(index)}
              onClick={() => choose(item)}
            >
              {item.icon}
              <span className="min-w-0 flex-1 truncate">{item.label}</span>
              {item.note && <span className="max-w-1/2 truncate text-xs text-muted-foreground">{item.note}</span>}
            </button>
          ))}
          {shown.length === 0 && <p className="p-3 text-sm text-muted-foreground">{NO_MATCHES}</p>}
        </div>
      </DialogContent>
    </Dialog>
  )
}
