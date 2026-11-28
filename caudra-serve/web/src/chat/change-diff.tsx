import { Columns2Icon } from "lucide-react"
import { lazy, Suspense, useRef, useState } from "react"

import type { ChangeView } from "@/acp/changes"
import { ON_HOVER, OVER_CODE } from "#web/chat/code-block"
import { Button } from "#web/components/ui/button"
import { DiffPending } from "#web/diff/pending"
import { useSplitFits } from "#web/diff/split-setting"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { cn } from "#web/lib/utils"

const DiffView = lazy(() => import("#web/diff/view"))

export const SIDE_BY_SIDE = "Side by side"

/** Both texts of one change, with the server's structure once it has one. */
export type ChangeTexts = Pick<ChangeView, "before" | "after"> & Partial<Pick<ChangeView, "structure" | "excerpt">>

/** One file's change in the chat, read-only: the diff, as tall as its rows up to a bound, with a
 * side by side toggle over it where it is wide enough. The card or row around it names the file. */
export function ChangeDiff({ path, view }: { path: string; view: ChangeTexts }) {
  const smallScreen = useSmallScreen()
  const [split, setSplit] = useState(false)
  const card = useRef<HTMLElement>(null)
  const fits = useSplitFits(card) && !smallScreen
  return (
    <section ref={card} className="group/code relative min-w-0 overflow-hidden rounded-md border" data-testid="change-diff">
      {fits && (
        <div className="flex justify-end px-1 pointer-fine:absolute pointer-fine:top-1 pointer-fine:right-1 pointer-fine:z-10 pointer-fine:px-0">
          <Button variant="ghost" size="icon-sm" className={cn(ON_HOVER, OVER_CODE)} aria-label={SIDE_BY_SIDE} title={SIDE_BY_SIDE} aria-pressed={split} onClick={() => setSplit(!split)}>
            <Columns2Icon aria-hidden />
          </Button>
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
            split={split && fits}
            fit
            compact
          />
        </Suspense>
      </div>
    </section>
  )
}
