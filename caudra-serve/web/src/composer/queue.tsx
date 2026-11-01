import { ArrowDownIcon, ArrowUpIcon, GripVerticalIcon, PencilIcon, XIcon } from "lucide-react"
import { useMemo, useState } from "react"
import { toast } from "sonner"

import type { QueueChange, QueueItem } from "@/acp/composer"
import { draftFromBlocks, draftRefusal, hasPrompt, promptLabel } from "@/composer/draft"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { chatOpenFor, useApp } from "@/store"

const NO_QUEUE: QueueItem[] = []
const QUEUE_DRAG = "application/x-caudra-queued-prompt"

function QueueRow({
  item,
  index,
  count,
  ready,
  change
}: {
  item: QueueItem
  index: number
  count: number
  ready: boolean
  change: (change: QueueChange) => Promise<boolean>
}) {
  const [edit, setEdit] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const draft = useMemo(() => draftFromBlocks(item.prompt), [item.prompt])
  const disabled = !ready || saving
  const move = (index: number) => {
    void change({ kind: "move", promptId: item.promptId, index })
  }
  return (
    <li
      className="min-w-0 rounded-lg border p-2"
      data-testid="queued-prompt"
      onDragOver={(event) => {
        if (ready && event.dataTransfer.types.includes(QUEUE_DRAG)) event.preventDefault()
      }}
      onDrop={(event) => {
        const promptId = event.dataTransfer.getData(QUEUE_DRAG)
        if (!ready || !promptId) return
        event.preventDefault()
        void change({ kind: "move", promptId, index })
      }}
    >
      <div className="queue-row-main">
        <div className="flex min-w-0 flex-1 items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            className="size-11 shrink-0 cursor-grab"
            draggable={!disabled}
            disabled={disabled}
            aria-label={`Reorder queued prompt ${index + 1}`}
            title="Drag to reorder, or use Arrow Up and Arrow Down"
            onDragStart={(event) => {
              event.dataTransfer.setData(QUEUE_DRAG, item.promptId)
              event.dataTransfer.effectAllowed = "move"
            }}
            onKeyDown={(event) => {
              if (event.key === "ArrowUp" && index > 0) {
                event.preventDefault()
                move(index - 1)
              }
              if (event.key === "ArrowDown" && index < count - 1) {
                event.preventDefault()
                move(index + 1)
              }
            }}
          >
            <GripVerticalIcon />
          </Button>
          <p className="min-w-0 flex-1 truncate text-sm" title={promptLabel(draft)}>
            {promptLabel(draft)}
          </p>
          <Button
            type="button"
            variant="ghost"
            className="size-11 shrink-0"
            disabled={disabled}
            aria-label="Edit queued prompt"
            onClick={() => setEdit(draft.text)}
          >
            <PencilIcon />
          </Button>
          <Button
            type="button"
            variant="ghost"
            className="size-11 shrink-0"
            disabled={disabled}
            aria-label="Remove queued prompt"
            onClick={() => {
              void change({ kind: "remove", promptId: item.promptId })
            }}
          >
            <XIcon />
          </Button>
        </div>
        <div className="flex items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="min-h-11"
            disabled={disabled || index === 0}
            aria-label={`Move queued prompt ${index + 1} up`}
            onClick={() => move(index - 1)}
          >
            <ArrowUpIcon />
            Up
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="min-h-11"
            disabled={disabled || index === count - 1}
            aria-label={`Move queued prompt ${index + 1} down`}
            onClick={() => move(index + 1)}
          >
            <ArrowDownIcon />
            Down
          </Button>
        </div>
      </div>
      {edit !== null && (
        <div className="space-y-2 pt-1">
          <Textarea
            value={edit}
            aria-label="Queued prompt"
            className="text-base"
            disabled={saving}
            onChange={(event) => setEdit(event.target.value)}
            autoFocus
          />
          <p className="text-xs text-muted-foreground">
            Attachments are kept. This prompt can start while you edit.
          </p>
          <div className="flex gap-2">
            <Button
              type="button"
              size="sm"
              className="min-h-11"
              disabled={disabled}
              onClick={async () => {
                const next = { ...draft, text: edit }
                const refusal = draftRefusal(next)
                if (refusal || !hasPrompt(next)) {
                  toast.error(refusal ?? "Enter a prompt or keep an attachment.")
                  return
                }
                setSaving(true)
                const prompt = [
                  ...(edit.trim() ? [{ type: "text" as const, text: edit }] : []),
                  ...item.prompt.filter((block) => block.type !== "text")
                ]
                if (await change({ kind: "edit", promptId: item.promptId, prompt })) setEdit(null)
                setSaving(false)
              }}
            >
              Save queued prompt
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="min-h-11"
              disabled={saving}
              onClick={() => setEdit(null)}
            >
              Cancel
            </Button>
          </div>
        </div>
      )}
    </li>
  )
}

export function PromptQueue({ sessionId }: { sessionId: string }) {
  const queue = useApp((state) => state.queuedPrompts[sessionId] ?? NO_QUEUE)
  const ready = useApp(
    (state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready"
  )
  const mutate = useApp((state) => state.mutateQueue)
  if (!queue.length) return null
  async function change(change: QueueChange): Promise<boolean> {
    try {
      await mutate(sessionId, change)
      return true
    } catch (error) {
      toast.error(error instanceof Error ? error.message : "Could not update the queue.")
      return false
    }
  }
  return (
    <section className="space-y-1 px-3 pt-2 pb-2" aria-label="Prompt queue">
      <p className="text-xs text-muted-foreground">{queue.length} queued · Shared across tabs</p>
      <ol className="max-h-60 space-y-1 overflow-y-auto overscroll-contain">
        {queue.map((item, index) => (
          <QueueRow
            key={item.promptId}
            item={item}
            index={index}
            count={queue.length}
            ready={ready}
            change={change}
          />
        ))}
      </ol>
    </section>
  )
}
