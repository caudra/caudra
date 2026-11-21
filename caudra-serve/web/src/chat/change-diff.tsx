import { lazy, Suspense, useRef, useState } from "react"

import type { ChangeView } from "@/acp/changes"
import { DiffLayoutToggle } from "#web/diff/layout-toggle"
import { DiffPending } from "#web/diff/pending"
import { useSplitFits } from "#web/diff/split-setting"
import { useSmallScreen } from "#web/hooks/use-mobile"

const DiffView = lazy(() => import("#web/diff/view"))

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
