import { lazy, Suspense, useContext, useMemo } from "react"

import { Streaming } from "@/chat/streaming"
import { useSnippetParser } from "#web/hooks/use-snippet-parser"
import { counted } from "#web/lib/clipboard"
import { draftedAdds, type DraftedAdd } from "@/sheet/draft"

const DrawingDraftPicture = lazy(() => import("#web/media/drawing-draft"))

/** What a draft's caption says the call adds, and to which drawing. */
export function addingTo(path: string | null, count: number): string {
  const elements = counted(count, "element", "elements")
  return path === null ? `Adding ${elements} to a drawing` : `Adding ${elements} to ${path}`
}

/** The elements the `drawing.add` and `drawing.create` calls of a snippet that has yet to run would
 * add, each call's as a greyed picture of them alone: they are what the model wrote so far, and
 * nothing is in the file yet. */
export function DrawingDrafts({ source }: { source: string }) {
  const parser = useSnippetParser()
  const busy = useContext(Streaming)
  const adds = useMemo(() => (parser ? draftedAdds(source, parser) : []), [source, parser])
  return adds.map((add, index) => <DrawingDraft key={index} add={add} busy={busy} />)
}

function DrawingDraft({ add, busy }: { add: DraftedAdd; busy: boolean }) {
  const caption = addingTo(add.path, add.skeletons.length)
  return (
    <figure className="tool-drawing-draft" aria-busy={busy} data-testid="drawing-draft">
      <figcaption className="tool-caption">{caption}</figcaption>
      <Suspense fallback={null}>
        <DrawingDraftPicture skeletons={add.skeletons} alt={caption} />
      </Suspense>
    </figure>
  )
}
