import { useEffect, useState, type RefObject } from "react"
import { ListTreeIcon } from "lucide-react"

import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { toggleSetting } from "#web/lib/toggle-setting"
import { cn } from "#web/lib/utils"

export const OUTLINE = "Outline"
const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"
const HEADING_SELECTOR = ["h1", "h2", "h3", "h4", "h5", "h6"].map(tag => `${tag}[id]`).join(",")
/** The band at the top of the preview whose headings count as being read: its upper 40%. */
const READING_BAND = "0px 0px -60% 0px"
/** How far each level indents its entry, in rem. */
const LEVEL_INDENT_REM = 0.75

/** Whether a wide screen shows the outline beside a Markdown file's preview. */
const useOutlineShown = toggleSetting("caudra-markdown-outline", { on: "shown", off: "hidden", fallback: false })

export type Heading = { id: string; text: string; level: number }

/** Scrolls `element` to the top of the scroller around it, smoothly unless the person asked for
 * less motion. */
export function revealElement(element: Element) {
  element.scrollIntoView({ behavior: matchMedia(REDUCED_MOTION).matches ? "auto" : "smooth", block: "start" })
}

function headingsIn(root: HTMLElement): Heading[] {
  return [...root.querySelectorAll<HTMLElement>(HEADING_SELECTOR)].map(heading => ({
    id: heading.id,
    text: heading.textContent?.trim() ?? "",
    level: Number(heading.tagName.slice(1)),
  }))
}

const sameHeadings = (a: Heading[], b: Heading[]) =>
  a.length === b.length && a.every((heading, index) => heading.id === b[index]!.id && heading.text === b[index]!.text && heading.level === b[index]!.level)

/** The headings with an anchor under `root`, kept as its content changes. */
export function useHeadings(root: RefObject<HTMLElement | null>): Heading[] {
  const [headings, setHeadings] = useState<Heading[]>([])
  useEffect(() => {
    const element = root.current
    if (!element) return
    const read = () => setHeadings(current => {
      const next = headingsIn(element)
      return sameHeadings(current, next) ? current : next
    })
    read()
    const observer = new MutationObserver(read)
    observer.observe(element, { childList: true, subtree: true, characterData: true })
    return () => observer.disconnect()
  }, [root])
  return headings
}

/** The id of the heading being read in `scroller`: the first in the band at its top, else the
 * last one that was. */
function useActiveHeading(scroller: RefObject<HTMLElement | null>, headings: Heading[]): string | null {
  const [active, setActive] = useState<string | null>(null)
  useEffect(() => {
    const root = scroller.current
    if (!root || headings.length === 0 || typeof IntersectionObserver === "undefined") return
    const reading = new Set<string>()
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        if (entry.isIntersecting) reading.add(entry.target.id)
        else reading.delete(entry.target.id)
      }
      const first = headings.find(heading => reading.has(heading.id))
      if (first) setActive(first.id)
    }, { root, rootMargin: READING_BAND })
    for (const heading of headings) {
      const element = root.ownerDocument.getElementById(heading.id)
      if (element) observer.observe(element)
    }
    return () => observer.disconnect()
  }, [scroller, headings])
  return active
}

function OutlineList({ headings, active, go }: { headings: Heading[]; active: string | null; go: (id: string) => void }) {
  const top = Math.min(...headings.map(heading => heading.level))
  return (
    <nav aria-label={OUTLINE}>
      <ul className="space-y-0.5 text-xs">
        {headings.map(heading => (
          <li key={heading.id} style={{ paddingLeft: `${(heading.level - top) * LEVEL_INDENT_REM}rem` }}>
            <button
              type="button"
              aria-current={heading.id === active ? "location" : undefined}
              className={cn("w-full rounded px-2 py-1 text-left hover:bg-muted pointer-coarse:min-h-11", heading.id === active ? "font-medium text-foreground" : "text-muted-foreground")}
              onClick={() => go(heading.id)}
            >
              {heading.text}
            </button>
          </li>
        ))}
      </ul>
    </nav>
  )
}

/** The headings of the Markdown file `scroller` shows, which a click scrolls to, with the one
 * being read marked: beside the preview on a wide screen while the toolbar's button shows it,
 * else in a popover from that button. Nothing for fewer than two headings. */
export function useOutline(scroller: RefObject<HTMLElement | null>, root: RefObject<HTMLElement | null>) {
  const headings = useHeadings(root)
  const active = useActiveHeading(scroller, headings)
  const narrow = usePhoneLayout()
  const [shown, setShown] = useOutlineShown()
  const [open, setOpen] = useState(false)
  const go = (id: string) => {
    const element = root.current?.ownerDocument.getElementById(id)
    if (element) revealElement(element)
    setOpen(false)
  }
  const listed = headings.length > 1
  const button = (pressed?: boolean) => (
    <button type="button" className="media-action" aria-label={OUTLINE} title={OUTLINE} aria-pressed={pressed} onClick={narrow ? undefined : () => setShown(!shown)}>
      <ListTreeIcon aria-hidden className="size-4" />
    </button>
  )
  return {
    headings,
    toggle: !listed ? null : narrow ? (
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>{button()}</PopoverTrigger>
        <PopoverContent align="end" className="max-h-96 w-64 max-w-[calc(100vw-1rem)] overflow-auto">
          <OutlineList headings={headings} active={active} go={go} />
        </PopoverContent>
      </Popover>
    ) : button(shown),
    aside: listed && !narrow && shown ? (
      <aside className="w-56 shrink-0 overflow-auto border-l p-2" data-testid="markdown-outline">
        <OutlineList headings={headings} active={active} go={go} />
      </aside>
    ) : null,
  }
}
