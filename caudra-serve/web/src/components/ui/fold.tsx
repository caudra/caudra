import { createContext, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react"

export const FOLD_TOGGLE = "data-fold-toggle"
export const FOLDED = "folded"
const EXPANDED = "expanded"
const SCREEN_READER_ONLY = /(?:^|\s)sr-only(?:\s|$)/

type Fold = { folded: boolean; setFolded: (folded: boolean) => void }
type Scrolled = [element: Element, top: number, left: number]

const FoldContext = createContext<Fold | null>(null)

export function useFold(foldable: boolean) {
  const [folded, setFolded] = useState(false)
  const fold = useMemo(() => (foldable ? { folded, setFolded } : null), [foldable, folded])
  const shut = fold?.folded ?? false
  return {
    fold,
    state: fold ? (shut ? FOLDED : EXPANDED) : undefined,
    withholds(event: KeyboardEvent): boolean {
      if (!shut) return false
      if (event.key !== "Escape") event.stopPropagation()
      return true
    },
  }
}

export function passOverFold(event: Event) {
  const toggle = event.currentTarget instanceof HTMLElement ? event.currentTarget.querySelector<HTMLElement>(`[${FOLD_TOGGLE}]`) : null
  if (!toggle) return
  toggle.tabIndex = -1
  queueMicrotask(() => toggle.removeAttribute("tabindex"))
}

export function FoldScope({ fold, children }: { fold: Fold | null; children: ReactNode }) {
  const reset = fold?.setFolded
  useEffect(() => () => reset?.(false), [reset])
  return <FoldContext value={fold}>{children}</FoldContext>
}

export function titleText(children: ReactNode, { asChild, className }: { asChild?: boolean; className?: string }): ReactNode {
  return asChild || SCREEN_READER_ONLY.test(className ?? "") ? children : <TitleFold>{children}</TitleFold>
}

function scrolledWithin(root: Element | null): Scrolled[] {
  if (!root) return []
  return [root, ...root.querySelectorAll("*")]
    .filter((element) => element.scrollTop !== 0 || element.scrollLeft !== 0)
    .map((element) => [element, element.scrollTop, element.scrollLeft])
}

function TitleFold({ children }: { children: ReactNode }) {
  const fold = useContext(FoldContext)
  const scrolled = useRef<Scrolled[]>([])
  const folded = fold?.folded ?? false
  useLayoutEffect(() => {
    if (folded) return
    for (const [element, top, left] of scrolled.current.splice(0)) {
      element.scrollTop = top
      element.scrollLeft = left
    }
  }, [folded])
  if (!fold) return children
  const Chevron = folded ? ChevronUpIcon : ChevronDownIcon
  return (
    <button
      type="button"
      data-fold-toggle=""
      aria-expanded={!folded}
      className="-mx-1 -my-0.5 flex w-[calc(100%+0.5rem)] cursor-pointer items-center gap-2 rounded-md px-1 py-0.5 [text-align:inherit] hover:bg-accent/60"
      onClick={(event) => {
        const toggle = event.currentTarget
        if (!folded) scrolled.current = scrolledWithin(toggle.closest("[data-fold]"))
        fold.setFolded(!folded)
        toggle.focus({ preventScroll: true })
      }}
    >
      <span className="min-w-0 flex-1">{children}</span>
      <Chevron aria-hidden className="size-4 shrink-0 text-muted-foreground" />
    </button>
  )
}
