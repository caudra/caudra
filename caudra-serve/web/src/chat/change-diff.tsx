import { lazy, Suspense, useEffect, useRef, useState } from "react"

import type { ChangeView, EditRequest } from "@/acp/changes"
import { DiffLayoutToggle } from "#web/diff/layout-toggle"
import { DiffPending } from "#web/diff/pending"
import { useSplitFits } from "#web/diff/split-setting"
import { useSmallScreen } from "#web/hooks/use-mobile"

const DiffView = lazy(() => import("#web/diff/view"))
/** Edits whose diffs this page keeps, so a card scrolled back into view does not ask again. */
const KEPT_VIEWS = 64
const views = new Map<string, Promise<ChangeView | null>>()

/** Both texts of one change, with the server's structure once it has one. */
export type ChangeTexts = Pick<ChangeView, "before" | "after"> & Partial<Pick<ChangeView, "structure" | "excerpt">>

/** One file's change in the chat, read-only: a layout toggle and the diff, as tall as its rows up
 * to a bound. The card or row around it names the file. */
export function ChangeDiff({ path, view }: { path: string; view: ChangeTexts }) {
  const smallScreen = useSmallScreen()
  const [split, setSplit] = useState(false)
  const card = useRef<HTMLElement>(null)
  const fits = useSplitFits(card)
  return (
    <section ref={card} className="min-w-0 overflow-hidden rounded-md border" data-testid="change-diff">
      {!smallScreen && (
        <div className="flex justify-end bg-muted/50 px-2 py-1.5">
          <DiffLayoutToggle split={split} fits={fits} onSplit={setSplit} />
        </div>
      )}
      <div className="max-h-[32rem] overflow-auto">
        <Suspense fallback={<DiffPending compact />}>
          <DiffView
            path={path}
            old={view.before}
            next={view.after}
            structure={view.structure}
            excerpt={view.excerpt}
            split={split && fits && !smallScreen}
            fit
            compact
          />
        </Suspense>
      </div>
    </section>
  )
}

/** The view `editDiff` gives of the edit `request` names: undefined while it is asked for, null
 * where it cannot be had. */
export function useEditView(editDiff: ((request: EditRequest) => Promise<ChangeView | null>) | undefined, request: EditRequest | null) {
  const key = request && editDiff ? JSON.stringify(request) : null
  const [view, setView] = useState<{ key: string; view: ChangeView | null }>()
  useEffect(() => {
    if (!key || !editDiff || !request) return
    let current = true
    let asked = views.get(key)
    if (!asked) {
      asked = editDiff(request).catch(() => null)
      void asked.then((view) => view ?? views.delete(key))
      views.set(key, asked)
      for (const old of views.keys()) if (views.size > KEPT_VIEWS) views.delete(old)
    }
    void asked.then((view) => current && setView({ key, view }))
    return () => {
      current = false
    }
  }, [key, editDiff])
  return key === null ? null : view?.key === key ? view.view : undefined
}
