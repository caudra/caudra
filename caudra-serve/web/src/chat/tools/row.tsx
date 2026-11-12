import { memo, useContext, useMemo } from "react"

import { askAbout, attend } from "@/chat/attention"
import { toolCiteLabel } from "@/chat/cite-source"
import { ToolBody } from "@/chat/tool-card"
import { ToolHeader } from "@/chat/tools/header"
import { headerOf, tierOf } from "@/chat/tools/model"
import { useOpen } from "@/chat/tools/pins"
import { toolEntry } from "@/chat/tools/registry"
import { ServicesContext, TranscriptContext, useItem } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { documentMedia, mediaKey } from "@/media/model"
import { MediaRow } from "@/media/row"

export const REVIEW_APPROVAL = "Review"

/** A call in its tier: a line that opens on request, a card that shows its
 * body, or a window over what a running call prints. The reader's choice of
 * open or closed outlives the row, and nothing the reader saw open closes by itself. */
export const ToolView = memo(function ToolView({ item }: { item: ToolItem }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const transcript = useContext(TranscriptContext)
  const { call } = item
  const parts = useMemo(() => headerOf(call), [call])
  const tier = tierOf(call)
  const [open, setOpen] = useOpen(`${sessionId}:${item.key}`, tier !== "row")
  const entry = toolEntry(call.structured?.card?.family, call.toolName)
  return (
    <section
      className="tool"
      data-tier={tier}
      data-open={open}
      data-testid="tool-card"
      data-cite={toolCiteLabel(call.toolName)}
      data-tool={call.toolName ?? ""}
      data-status={call.execution}
    >
      <ToolHeader
        parts={parts}
        icon={entry.icon}
        open={open}
        onToggle={() => setOpen(!open)}
        action={
          call.execution === "awaitingApproval" && (
            <Button type="button" size="xs" variant="outline" className="tool-action" onClick={() => attend(askAbout(transcript.get(), item.id))}>
              {REVIEW_APPROVAL}
            </Button>
          )
        }
      />
      {open && (
        <div className="tool-body">
          <ToolBody item={item} />
        </div>
      )}
    </section>
  )
})

/** The call `id` names in the transcript around it, with the documents it made. */
export const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useItem(id)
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
