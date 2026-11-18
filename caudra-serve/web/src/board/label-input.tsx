import { useEffect, useId, useRef, useState } from "react"

import { Input } from "#web/components/ui/input"
import { LabelChip } from "./lane"

type LabelInputProps = {
  value: string
  setValue: (value: string) => void
  /** The labels to offer for what `value` holds, best first. */
  suggestions: string[]
  add: (label: string) => void
  disabled: boolean
}

/** A field that adds labels, offering `suggestions` from focus on. The arrow
 * keys pick one and Enter adds it. Enter with none picked adds what is typed. */
export function LabelInput({ value, setValue, suggestions, add, disabled }: LabelInputProps) {
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(-1)
  const list = useRef<HTMLDivElement>(null)
  const id = useId()
  const shown = open && suggestions.length > 0
  const picked = shown ? suggestions[active] : undefined
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" })
  }, [active])
  const choose = (label: string) => { add(label); setActive(-1) }
  return <div className="relative">
    <Input role="combobox" aria-label="Add label" aria-autocomplete="list" aria-expanded={shown} aria-controls={shown ? id : undefined}
      aria-activedescendant={picked === undefined ? undefined : `${id}-${active}`}
      placeholder="Add a label, then Enter" value={value} disabled={disabled} className="h-8 text-sm" autoComplete="off"
      onFocus={() => setOpen(true)}
      onBlur={() => { setOpen(false); setActive(-1) }}
      onChange={event => { setValue(event.target.value); setOpen(true); setActive(-1) }}
      onKeyDown={event => {
        if (event.nativeEvent.isComposing) return
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault()
          setOpen(true)
          setActive(index => Math.max(-1, Math.min(suggestions.length - 1, index + (event.key === "ArrowDown" ? 1 : -1))))
        } else if (event.key === "Escape" && shown) {
          event.preventDefault()
          setOpen(false)
          setActive(-1)
        } else if ((event.key === "Enter" || event.key === ",") && (picked !== undefined || value.trim())) {
          event.preventDefault()
          choose(picked ?? value)
        }
      }} />
    {shown && <div ref={list} id={id} role="listbox" aria-label="Label suggestions" className="absolute inset-x-0 top-full z-50 mt-1 max-h-48 overflow-y-auto overscroll-contain rounded-md border bg-popover p-1 shadow-md">
      {suggestions.map((label, index) => <div key={label} id={`${id}-${index}`} role="option" aria-selected={index === active}
        className="flex min-h-8 cursor-default items-center rounded-sm px-2 aria-selected:bg-accent pointer-coarse:min-h-11"
        onPointerDown={event => event.preventDefault()} onPointerMove={() => setActive(index)} onClick={() => choose(label)}>
        <LabelChip label={label} />
      </div>)}
    </div>}
  </div>
}
