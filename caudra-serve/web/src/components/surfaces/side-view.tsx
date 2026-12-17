import { ChevronLeftIcon, XIcon, type LucideIcon } from "lucide-react"
import { useEffect, useLayoutEffect, useRef, useState, type ElementType, type ReactNode, type RefObject } from "react"

import { Button } from "#web/components/ui/button"
import { Sheet, SheetContent, SheetTitle } from "#web/components/ui/sheet"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { BACK_TO_MAIN } from "@/chat/children/words"
import "#web/chat/children/children.css"

/** How wide the pane must be to show a side view beside the conversation. */
export const SPLIT_MIN_PX = 1100
const ESCAPE = "Escape"
/** What answers Escape itself, so it never also closes the side view. */
const OWNS_ESCAPE = '[role="menu"], [role="listbox"], [role="dialog"], [role="search"], [data-radix-popper-content-wrapper]'
/** The pane the view shows in, whose Escape closes one shown over the conversation. */
const CHAT_PANE = '[data-testid="chat"]'
const CLOSES_VIEW = "data-closes-child"
const SIDE_VIEW = "data-side-view"
const SHEET = '[data-mode="sheet"]'

/** Beside the conversation where the pane is wide, over it where it is not, and the whole screen on a phone. */
export type SideViewMode = "split" | "inplace" | "sheet"

/** Where a side view shows in the pane `pane`, as wide as it is now. */
export function useSideViewMode(pane: HTMLElement | null): SideViewMode {
  const phone = useSmallScreen()
  const [wide, setWide] = useState(false)
  useLayoutEffect(() => {
    if (pane === null) return
    const observer = new ResizeObserver(([entry]) => setWide(entry.contentRect.width >= SPLIT_MIN_PX))
    observer.observe(pane)
    return () => observer.disconnect()
  }, [pane])
  return phone ? "sheet" : wide ? "split" : "inplace"
}

function focusClose(view: HTMLElement | null) {
  view?.querySelector<HTMLElement>(`[${CLOSES_VIEW}]`)?.focus()
}

function inSideView(element: Element): boolean {
  return element.closest(`[${SIDE_VIEW}]`) !== null
}

/** Moves focus to the view's own close button as it opens, and back to what
 * opened it as it closes, unless the reader moved focus elsewhere meanwhile
 * or another side view took it. The opener may have gone or been hidden by
 * the list, so a visible element `openers` selects stands in for it. Focus
 * goes back once the commit is done, when the conversation is no longer
 * inert. The sheet mounts its content later, so it focuses its close button itself. */
function useFocusHandoff(view: RefObject<HTMLElement | null>, openers: string) {
  useLayoutEffect(() => {
    const active = document.activeElement
    const opener = active instanceof HTMLElement && active !== document.body && !inSideView(active) ? active : null
    const chat = view.current?.closest(CHAT_PANE) ?? document
    focusClose(view.current)
    return () => {
      const focused = document.activeElement
      if (focused !== null && focused !== document.body && !inSideView(focused)) return
      queueMicrotask(() => {
        const now = document.activeElement
        if (now !== null && inSideView(now)) return
        const target = [opener, ...chat.querySelectorAll<HTMLElement>(openers)].find((candidate) => candidate?.isConnected && candidate.checkVisibility({ visibilityProperty: true }))
        target?.focus()
      })
    }
  }, [view, openers])
}

/** A field holding a draft, which Escape leaves alone, as the main composer does. */
function holdsDraft(target: Element | null): boolean {
  return (target instanceof HTMLTextAreaElement || target instanceof HTMLInputElement) && target.value !== ""
}

/** Whether Escape on `target` closes the view `view` shown as `mode`: from
 * anywhere in its pane while it covers the conversation, and only from inside
 * it while it sits beside. Something that answers Escape itself, or a field
 * holding a draft, keeps it. */
export function escapeCloses(target: Element | null, view: HTMLElement | null, mode: Exclude<SideViewMode, "sheet">): boolean {
  if (target?.closest(OWNS_ESCAPE) || holdsDraft(target)) return false
  if (mode === "split") return view?.contains(target) === true
  return target === document.body || view?.closest(CHAT_PANE)?.contains(target) === true
}

/** Whether the sheet stays open on the Escape its dialog heard from `target`:
 * something inside it answers Escape, or a field in it holds a draft. */
export function sheetKeepsEscape(target: Element | null): boolean {
  const owner = target?.closest(OWNS_ESCAPE) ?? null
  return (owner !== null && !owner.matches(SHEET)) || holdsDraft(target)
}

/** Closes the view on an Escape that `escapeCloses` lets through. The sheet's dialog answers its own. */
function useEscapeCloses(view: RefObject<HTMLElement | null>, mode: SideViewMode, close: () => void) {
  useEffect(() => {
    if (mode === "sheet") return
    const closes = (event: KeyboardEvent) => {
      if (event.key !== ESCAPE || event.defaultPrevented || event.isComposing) return
      if (escapeCloses(event.target instanceof Element ? event.target : null, view.current, mode)) close()
    }
    document.addEventListener("keydown", closes)
    return () => document.removeEventListener("keydown", closes)
  }, [view, mode, close])
}

interface SideViewProps {
  mode: SideViewMode
  close: () => void
  /** The close button's name beside the conversation; over it the button goes back to it. */
  closeLabel: string
  /** Selects the visible openers that take focus back should the one that opened the view be gone. */
  openers: string
  /** The region's name. */
  label: string
  icon: LucideIcon
  title: string
  /** The title is code, such as a command. */
  mono?: boolean
  /** Before the title, such as the way back up to a parent. */
  steps?: ReactNode
  /** After the title in the head: its state, time and menu. */
  head: ReactNode
  /** The `data-*` marks and test id the view's root carries. */
  marks: Record<string, string | boolean>
  children: ReactNode
}

/** What a session shows beside its conversation, over it, or as a sheet on a
 * phone: a head with the way back, the title and `head`, then `children`.
 * Escape closes it, and closing gives focus back to what opened it. On a
 * phone it is a dialog over the page, which keeps focus inside it. */
export function SideView({ mode, close, closeLabel, openers, label, icon: Icon, title, mono = false, steps, head, marks, children }: SideViewProps) {
  const view = useRef<HTMLElement>(null)
  const sheet = mode === "sheet"
  useFocusHandoff(view, openers)
  useEscapeCloses(view, mode, close)
  const Title: ElementType = sheet ? SheetTitle : "h2"
  const body = (
    <>
      <header className="child-head">
        {mode === "split" ? (
          <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={closeLabel} title={closeLabel} onClick={close} {...{ [CLOSES_VIEW]: true }}>
            <XIcon />
          </Button>
        ) : (
          <Button type="button" variant="ghost" size="sm" className="min-h-11 md:min-h-8" onClick={close} data-testid="back-to-main" {...{ [CLOSES_VIEW]: true }}>
            <ChevronLeftIcon />
            {BACK_TO_MAIN}
          </Button>
        )}
        {steps}
        <span className="child-name tool-header">
          <Icon className="tool-icon" aria-hidden />
          <Title className="delegation-label" data-mono={mono || undefined} title={title}>{title}</Title>
        </span>
        {head}
      </header>
      {children}
    </>
  )
  const root = { "data-mode": mode, [SIDE_VIEW]: true, ...marks }
  if (sheet) {
    return (
      <Sheet open onOpenChange={(open) => open || close()}>
        <SheetContent
          ref={view as RefObject<HTMLDivElement>}
          side="bottom"
          showCloseButton={false}
          foldable={false}
          aria-describedby={undefined}
          className="child-view"
          onOpenAutoFocus={(event) => {
            event.preventDefault()
            focusClose(view.current)
          }}
          onCloseAutoFocus={(event) => event.preventDefault()}
          onEscapeKeyDown={(event) => sheetKeepsEscape(event.target instanceof Element ? event.target : null) && event.preventDefault()}
          {...root}
        >
          {body}
        </SheetContent>
      </Sheet>
    )
  }
  return (
    <section ref={view} className="child-view" role="region" aria-label={label} {...root}>
      {body}
    </section>
  )
}
