import { memo, useContext, useMemo } from "react"

import { askAbout, attend } from "@/chat/attention"
import { isOpen } from "@/chat/calls"
import { toolCiteLabel } from "@/chat/cite-source"
import { OpenFull } from "@/chat/file-link"
import { endsTimeline } from "@/chat/timeline"
import { CallBody } from "@/chat/tools/bodies/call"
import { placeOf } from "@/chat/tools/bodies/registry"
import { ToolHeader } from "@/chat/tools/header"
import { useHeldHeight } from "@/chat/tools/held-height"
import { headerOf, tierOf } from "@/chat/tools/model"
import { useEver, useOpen } from "@/chat/tools/pins"
import { ProvenanceNote } from "@/chat/tools/provenance"
import { toolEntry } from "@/chat/tools/registry"
import { ServicesContext, TranscriptContext, useShownItem, useTranscript } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { documentMedia, mediaKey } from "@/media/model"
import { MediaRow } from "@/media/row"

export const REVIEW_APPROVAL = "Review"

/** A call in its tier: a line that opens on request, a card that shows its
 * body, or a window over what a running call prints. The reader's choice of
 * open or closed outlives the row, and nothing the reader saw open closes by
 * itself. The chevron only opens and closes it; `Open full` takes its file or
 * change to the workbench. While it runs, and after that for as long as it is
 * the last row, its body never gets shorter. */
export const ToolView = memo(function ToolView({ item }: { item: ToolItem }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const { call } = item
  const parts = useMemo(() => headerOf(call), [call])
  const live = tierOf(call)
  const tier = useEver(`${sessionId}:${item.key}:window`, live === "window") && live !== "window" ? "card" : live
  const [open, setOpen] = useOpen(`${sessionId}:${item.key}`, tier !== "row")
  const last = useTranscript((state) => endsTimeline(state, item.key))
  const held = useHeldHeight(isOpen(call.execution) || last, call.attempt)
  const entry = toolEntry(call.structured?.card?.family, call.toolName)
  const output = call.structured?.output
  const place = open && output && !("deferred" in output) ? placeOf(output) : null
  return (
    <section
      className="tool"
      data-tier={tier}
      data-open={open}
      data-testid="tool-card"
      data-cite={toolCiteLabel(call.toolName)}
      data-tool={call.toolName ?? ""}
      data-status={call.execution}
      data-provenance={call.provenance}
    >
      <ToolHeader
        parts={parts}
        icon={entry.icon}
        open={open}
        onToggle={() => setOpen(!open)}
        action={
          call.execution === "awaitingApproval" ? (
            <Button type="button" size="xs" variant="outline" className="tool-action" onClick={() => attend(askAbout(transcript.get(), item.id))}>
              {REVIEW_APPROVAL}
            </Button>
          ) : (
            place && <OpenFull place={place} />
          )
        }
      />
      {open && (
        <div ref={held} className="tool-body">
          <CallBody item={item} tier={tier} />
          <ProvenanceNote call={call} />
        </div>
      )}
    </section>
  )
})

/** The call `id` names in the transcript around it, with the documents it made. */
export const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useShownItem(id)
  if (item?.type !== "tool") return null
  return (
    <>
      <ToolView item={item} />
      {documentMedia(item.call.structured?.documents).map((document) => (
        <MediaRow key={mediaKey(document)} item={document} />
      ))}
    </>
  )
})
