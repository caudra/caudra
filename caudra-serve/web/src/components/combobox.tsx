import { useEffect, useId, useRef, useState, type ComponentProps } from "react"
import { CheckIcon, ChevronDownIcon } from "lucide-react"
import { cn } from "cn"

import { Sticky, StickyScope } from "#web/components/surfaces/sticky"
import { Input } from "#web/components/ui/input"
import { matchingOptions, type OptionGroup } from "@/lib/options"

/** A text field over a list of `groups`, which typing filters. The list opens on a click, on typing, and on an arrow
 * key, never on focus alone, so a dialog that focuses the field leaves it closed. The arrow keys move through it,
 * Enter picks, and Escape closes it. The field keeps whatever is typed, unless `strict`: then only an option counts,
 * Enter picks the first match, and `onOpen` empties the field for the filter. A dialog around it asks
 * {@link keepsEscape} whether an Escape is the list's. */
export function Combobox({ value, current = value, groups, listLabel, strict = false, onType, onPick, onOpen, onClose, className, ...input }: {
  value: string
  /** The option in force, which the list marks. */
  current?: string
  groups: readonly OptionGroup[]
  listLabel: string
  strict?: boolean
  onType: (text: string) => void
  onPick: (value: string) => void
  onOpen?: () => void
  onClose?: () => void
} & Omit<ComponentProps<typeof Input>, "value" | "onChange" | "onClick" | "onBlur" | "onKeyDown" | "role">) {
  const id = useId()
  const list = useRef<HTMLDivElement>(null)
  const [open, setOpen] = useState(false)
  const [typed, setTyped] = useState(false)
  const first = strict ? 0 : -1
  const [active, setActive] = useState(first)
  const shown = matchingOptions(groups, typed ? value : "")
  const options = shown.flatMap((group) => group.options)
  const expanded = open && options.length > 0
  const picked = expanded ? options[active] : undefined
  const show = () => {
    if (open) return
    setOpen(true)
    onOpen?.()
  }
  const close = () => {
    setOpen(false)
    setTyped(false)
    setActive(first)
    onClose?.()
  }
  const pick = (option: string) => {
    onPick(option)
    close()
  }
  useEffect(() => {
    if (expanded) list.current?.scrollIntoView({ block: "nearest" })
  }, [expanded, options.length])
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" })
  }, [active])
  return (
    <div className="relative">
      <Input
        autoComplete="off"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        {...input}
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={expanded}
        aria-controls={expanded ? id : undefined}
        aria-activedescendant={picked && `${id}-${active}`}
        value={value}
        className={cn("pr-8", className)}
        onClick={show}
        onBlur={close}
        onChange={(event) => {
          show()
          setTyped(true)
          setActive(first)
          onType(event.target.value)
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault()
            show()
            if (expanded || !strict) setActive(Math.max(first, Math.min(options.length - 1, active + (event.key === "ArrowDown" ? 1 : -1))))
          } else if (event.key === "Escape" && expanded) {
            event.preventDefault()
            close()
          } else if (event.key === "Enter" && picked) {
            event.preventDefault()
            pick(picked.value)
          } else if (strict && event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
            show()
          }
        }}
      />
      <ChevronDownIcon aria-hidden className="pointer-events-none absolute top-1/2 right-2 size-4 -translate-y-1/2 text-muted-foreground" />
      {expanded && (
        <div
          ref={list}
          id={id}
          role="listbox"
          aria-label={listLabel}
          className="absolute inset-x-0 top-full z-20 mt-1 max-h-64 overflow-y-auto overscroll-contain rounded-lg bg-popover p-1 text-sm text-popover-foreground shadow-md ring-1 ring-foreground/10 [--sticky-inset:-0.25rem] [--sticky-surface:var(--popover)]"
          onMouseDown={(event) => event.preventDefault()}
        >
          {shown.map((group, at) => {
            const start = shown.slice(0, at).reduce((count, before) => count + before.options.length, 0)
            const rows = group.options.map((option, index) => (
              <div
                key={option.value}
                id={`${id}-${start + index}`}
                role="option"
                aria-selected={start + index === active}
                aria-current={option.value === current || undefined}
                className="flex min-h-8 cursor-default items-center gap-2 rounded-md px-2 py-1 aria-selected:bg-accent aria-selected:text-accent-foreground pointer-coarse:min-h-11"
                onPointerMove={() => setActive(start + index)}
                onClick={() => pick(option.value)}
              >
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="wrap-anywhere">{option.label}</span>
                  {option.detail && <span className="text-xs wrap-anywhere text-muted-foreground">{option.detail}</span>}
                </span>
                {option.value === current && <CheckIcon aria-hidden className="size-4 shrink-0" />}
              </div>
            ))
            if (group.label === undefined) return rows
            return (
              <div key={group.label} role="group" aria-labelledby={`${id}-group-${at}`}>
                <StickyScope><Sticky id={`${id}-group-${at}`} className="-mx-1 -mb-px px-3 pt-2 pb-1 text-xs font-medium text-muted-foreground">{group.label}</Sticky></StickyScope>
                {rows}
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}

/** Whether Escape pressed in `target` closes an open list there rather than the dialog around it. */
export const keepsEscape = (target: EventTarget | null) => target instanceof Element && target.matches('[role="combobox"][aria-expanded="true"]')
