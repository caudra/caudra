import { CodeIcon, EyeIcon } from "lucide-react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { choiceSetting } from "#web/lib/choice-setting"
import { previewKind } from "@/media/model"

export type DiffView = "text" | "rendered"
/** The formats whose diff also shows each side as it renders. */
export type RenderedKind = "markdown" | "html"
export const DIFF_VIEWS: readonly DiffView[] = ["text", "rendered"]
export const DIFF_VIEW = "Diff view"
export const TEXT_DIFF = "Text"
export const RENDERED_DIFF = "Rendered"
/** Toolbar-sized options whose hit area still reaches 44px. */
export const TOGGLE_OPTION = "relative h-8 px-2.5 text-xs after:absolute after:inset-x-0 after:-inset-y-1.5"
const RENDERED_KINDS: readonly RenderedKind[] = ["markdown", "html"]
const DIFF_VIEW_SETTING = choiceSetting("caudra-diff-view", DIFF_VIEWS, "text")

/** How the diffs of files that render show, as this browser last chose. */
export const useDiffView = DIFF_VIEW_SETTING.use
export const setDiffView = DIFF_VIEW_SETTING.set

/** The rendered format of the file at `path`, null for one whose diff shows as text alone. */
export function renderedKind(path: string): RenderedKind | null {
  const kind = previewKind({ filename: path })
  return RENDERED_KINDS.find((rendered) => rendered === kind) ?? null
}

/** Text or Rendered, marking how a diff of a file that renders shows. */
export function DiffViewToggle({ view, onView }: { view: DiffView; onView: (view: DiffView) => void }) {
  return (
    <ToggleGroup
      type="single"
      role="radiogroup"
      aria-label={DIFF_VIEW}
      variant="outline"
      spacing={0}
      value={view}
      onValueChange={(value) => {
        const chosen = DIFF_VIEWS.find((choice) => choice === value)
        if (chosen) onView(chosen)
      }}
    >
      <ToggleGroupItem value="text" className={TOGGLE_OPTION}>
        <CodeIcon aria-hidden />{TEXT_DIFF}
      </ToggleGroupItem>
      <ToggleGroupItem value="rendered" className={TOGGLE_OPTION}>
        <EyeIcon aria-hidden />{RENDERED_DIFF}
      </ToggleGroupItem>
    </ToggleGroup>
  )
}
