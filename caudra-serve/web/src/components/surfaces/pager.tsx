import type { ReactNode } from "react"
import { ChevronLeftIcon, ChevronRightIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { pageOf, usePage } from "@/lib/pages"

export const PREVIOUS_PAGE = "Previous"
export const NEXT_PAGE = "Next"
export const pageText = (page: number, pages: number) => `Page ${page + 1} of ${pages}`

/** Buttons to the page before and after `page`, with where it stands; nothing when one page holds the list. */
export function Pager({ page, pages, onPage, label }: { page: number; pages: number; onPage: (page: number) => void; label: string }) {
  if (pages <= 1) return null
  return (
    <nav aria-label={label} className="flex items-center justify-between gap-2 text-sm text-muted-foreground" data-testid="pager">
      <Button size="sm" variant="outline" disabled={page === 0} onClick={() => onPage(page - 1)} className="pointer-coarse:min-h-11" data-testid="pager-previous">
        <ChevronLeftIcon aria-hidden />
        {PREVIOUS_PAGE}
      </Button>
      <span aria-live="polite" className="tabular-nums" data-testid="pager-page">{pageText(page, pages)}</span>
      <Button size="sm" variant="outline" disabled={page === pages - 1} onClick={() => onPage(page + 1)} className="pointer-coarse:min-h-11" data-testid="pager-next">
        {NEXT_PAGE}
        <ChevronRightIcon aria-hidden />
      </Button>
    </nav>
  )
}

/** `items` a page at a time, each drawn by `render`, back to the first page each time `resetKey` changes. */
export function PagedList<T>({ items, render, label, resetKey, className }: { items: readonly T[]; render: (item: T) => ReactNode; label: string; resetKey?: unknown; className?: string }) {
  const [page, setPage] = usePage(resetKey)
  const shown = pageOf(items, page)
  return (
    <>
      <ul className={className}>{shown.rows.map(render)}</ul>
      <Pager page={shown.page} pages={shown.pages} onPage={setPage} label={label} />
    </>
  )
}
