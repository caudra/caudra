import { useLayoutEffect, useRef, useState, type ComponentProps, type ReactNode } from "react"
import { flushSync } from "react-dom"
import { cn } from "cn"
import { ChevronDownIcon, ChevronRightIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useTouchTargets } from "#web/hooks/use-mobile"
import { useHover } from "#web/hooks/use-hover"
import type { ChangeRow, Status } from "./model"
import type { GitRunner } from "./use-git"

/** Shows its children only while the row or header around it is hovered or
 * focused, and always on a screen without hover. */
export const ON_HOVER = "flex shrink-0 items-center [@media(hover:hover)]:opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100 has-[[aria-expanded=true]]:opacity-100"
/** A row of a file tree, whose `ON_HOVER` children show while it is hovered or focused. */
export const ROW = "group/row flex min-h-[22px] items-center pr-1 hover:bg-accent focus-within:bg-accent"
/** How far each level of a file tree indents its rows, in pixels. */
const INDENT = 12
/** How far a panel's file tree starts its rows from its left edge, in pixels. */
export const TREE_START = 8
/** The width of `Chevron`, whose middle each level's indent guide runs down. */
const CHEVRON_PX = 16
/** The height of a file tree row, which its 24px action buttons set. */
const ROW_HEIGHT = 24
/** Rows where `index.css` makes every button at least 44px tall. */
const TOUCH_ROW_HEIGHT = 44
/** What first reached an `Action`: a mouse, or the keyboard focusing its wrapper or its button. */
type Armed = "pointer" | "wrapper" | "button"

const TREE_MOVES = new Map<string, number | "first" | "last">([["ArrowDown", 1], ["ArrowUp", -1], ["Home", "first"], ["End", "last"]])

const STATUS_TONE: Record<Status, string> = {
  M: "text-(--git-modified)",
  R: "text-(--git-modified)",
  A: "text-(--git-added)",
  U: "text-(--git-added)",
  D: "text-destructive",
  "!": "text-destructive",
}

/** An icon button named `label`, its tooltip `reason` when that turns it off,
 * else `label` over any `detail`. Until a mouse reaches it or the keyboard
 * focuses it, it renders without the tooltip's machinery, which a list of a
 * few hundred rows would otherwise mount, and every Activity that hides or
 * shows them renders again. */
export function Action({ label, reason, detail, children, className, disabled, ...props }: { label: string; reason?: string | null; detail?: string | null } & ComponentProps<"button">) {
  const [armed, setArmed] = useState<Armed | null>(null)
  const hover = useHover()
  if (!armed && hover.hovered) setArmed("pointer")
  const pressed = useRef(false)
  const wrapper = useRef<HTMLSpanElement>(null)
  const button = useRef<HTMLButtonElement>(null)
  useLayoutEffect(() => {
    if (armed === "wrapper") wrapper.current?.focus()
    if (armed === "button") button.current?.focus()
  }, [armed])
  const trigger = <span ref={wrapper} className="inline-flex" tabIndex={reason ? 0 : undefined}
    {...(!armed && hover.events)}
    onPointerDown={armed ? undefined : () => { hover.cancel(); pressed.current = true }}
    onBlur={armed ? undefined : () => { pressed.current = false }}
    onFocus={armed ? undefined : event => { if (!pressed.current) flushSync(() => setArmed(event.target === event.currentTarget ? "wrapper" : "button")) }}>
    <Button ref={button} variant="ghost" size="icon-xs" aria-label={label} disabled={disabled || !!reason} className={cn("rounded-sm", className)} {...props}>{children}</Button>
  </span>
  if (!armed) return trigger
  return <Tooltip defaultOpen disableHoverableContent onOpenChange={open => { if (!open) hover.cancel() }}>
    <TooltipTrigger asChild>{trigger}</TooltipTrigger>
    <TooltipContent>{reason ?? (detail ? <>{label}<br /><span className="opacity-70">{detail}</span></> : label)}</TooltipContent>
  </Tooltip>
}

/** The height of a virtualized file tree's rows, taller on touch screens. */
export function useRowHeight(): number {
  return useTouchTargets() ? TOUCH_ROW_HEIGHT : ROW_HEIGHT
}

/** Where an arrow, Home or End key moves focus from row `index` of `count`, or null for another key. */
export function treeMove(key: string, index: number, count: number): number | null {
  const move = TREE_MOVES.get(key)
  return move === undefined ? null : move === "first" ? 0 : move === "last" ? count - 1 : index + move
}

export function StatusLetter({ status }: { status: Status }) {
  return <span aria-hidden className={cn("w-4 shrink-0 text-center font-mono text-xs font-semibold", STATUS_TONE[status])}>{status}</span>
}

/** A changed file's name, struck through when deleted, its folder in a list,
 * and `← old` when a rename moved it. */
export function FileName({ row }: { row: Extract<ChangeRow, { kind: "file" }> }) {
  return <>
    <span className={cn("shrink-0 truncate", row.status === "D" && "line-through")}>{row.name}</span>
    {row.directory && <span className="min-w-0 truncate text-xs text-muted-foreground">{row.directory}</span>}
    {row.from && <span className="min-w-0 truncate text-xs text-muted-foreground">← {row.from}</span>}
  </>
}

export function Chevron({ open }: { open: boolean }) {
  return open ? <ChevronDownIcon className="size-4 shrink-0" /> : <ChevronRightIcon className="size-4 shrink-0" />
}

/** The room a folder's `Chevron` takes, which lines a file's icon up with its sibling folders'. */
export function ChevronSpace() {
  return <span aria-hidden className="size-4 shrink-0" />
}

/** A tree row's indent, `start` pixels and then one `INDENT` per level of
 * `depth`, with a guide line down the middle of each ancestor's chevron.
 * `gap` is the flex gap the row puts between the indent and the chevron. */
export function Indent({ depth, start, gap = 0 }: { depth: number; start: number; gap?: number }) {
  return <span aria-hidden className="relative shrink-0 self-stretch" style={{ width: start + depth * INDENT }}>
    {Array.from({ length: depth }, (_, level) =>
      <span key={level} className="pointer-events-none absolute inset-y-0 w-px bg-border" style={{ left: start + level * INDENT + gap + CHEVRON_PX / 2 }} />)}
  </span>
}

/** A collapsible part of the panel, VS Code style: a chevron and title, with
 * `actions` shown on hover. */
export function Section({ title, note, open, toggle, actions, children, className }: { title: string; note?: string; open: boolean; toggle: () => void; actions?: ReactNode; children: ReactNode; className?: string }) {
  return <div className={cn("flex min-h-0 flex-col", className)}>
    <div className="group/row flex min-h-[22px] shrink-0 items-center pr-1">
      <button aria-expanded={open} onClick={toggle} className="flex h-full min-w-0 flex-1 items-center gap-0.5 text-left text-[11px] font-bold tracking-wide uppercase">
        <Chevron open={open} />
        <span className="truncate">{title}</span>
        {note && <span className="ml-1.5 shrink-0 font-normal tracking-normal normal-case text-muted-foreground">{note}</span>}
      </button>
      {open && <div className={ON_HOVER}>{actions}</div>}
    </div>
    {open && children}
  </div>
}

/** The last Git operation's output, when it failed or the user asked to see it. */
export function GitOutputPanel({ git }: { git: GitRunner }) {
  if (!git.output) return null
  return <div className="max-h-48 shrink-0 overflow-auto border-t p-2">
    <div className="flex items-center justify-between text-xs"><span>{git.output.title}</span><button className="wb-action" onClick={() => git.setOutput(null)}>Dismiss</button></div>
    <pre role={git.output.failed ? "alert" : "status"} className={cn("text-xs break-all whitespace-pre-wrap", git.output.failed && "text-destructive")}>{git.output.text}</pre>
  </div>
}
