import { ArrowDownIcon, ArrowUpIcon, PencilIcon, XIcon } from "lucide-react"
import { useState } from "react"
import { toast } from "sonner"

import { controllerLabel, type OwnerQueueChange, type OwnerQueueItem } from "@/acp/controls"
import {
  ADMISSION_ACTIONS,
  DELIVERY_NAMES,
  DELIVERY_TIPS,
  EDITING_TEXT,
  LANE_NAMES,
  laneActions,
  otherDelivery,
} from "@/composer/lanes"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { chatOpenFor, controlsOf, useApp } from "@/store"

const CHANGE_FAILED = "Could not update the queue."

type Change = (change: OwnerQueueChange) => Promise<boolean>

function OwnerQueueRow({
  item,
  index,
  count,
  ready,
  change,
}: {
  item: OwnerQueueItem
  index: number
  count: number
  ready: boolean
  change: Change
}) {
  const [edit, setEdit] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const actions = laneActions(item)
  const disabled = !ready || saving
  return (
    <li className="min-w-0 rounded-md bg-muted/50 px-2 py-1" data-testid="owner-queued-prompt" data-lane={item.lane}>
      <div className="flex min-w-0 items-center gap-1">
        <span className="shrink-0 rounded-full border px-2 text-[11px] leading-5 text-muted-foreground">{LANE_NAMES[item.lane]}</span>
        <p className="min-w-0 flex-1 truncate text-sm" title={item.summary}>
          {item.summary}
        </p>
        <span className="shrink-0 text-xs text-muted-foreground">{item.editing ? EDITING_TEXT : controllerLabel(item.controller)}</span>
        {actions.edit && (
          <Button
            type="button"
            variant="ghost"
            className="size-8 shrink-0 pointer-coarse:size-11"
            disabled={disabled}
            aria-label="Edit queued prompt"
            onClick={() => setEdit(item.summary)}
          >
            <PencilIcon />
          </Button>
        )}
        {actions.remove && (
          <Button
            type="button"
            variant="ghost"
            className="size-8 shrink-0 pointer-coarse:size-11"
            disabled={disabled}
            aria-label="Delete queued prompt"
            data-keeps-keyboard
            onClick={() => void change({ kind: "remove", id: item.id })}
          >
            <XIcon />
          </Button>
        )}
      </div>
      {(actions.move || actions.admissions.length > 0) && (
        <div className="flex flex-wrap items-center gap-1">
          {actions.move && (
            <>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="min-h-8 pointer-coarse:min-h-11"
                disabled={disabled || index === 0}
                aria-label={`Move queued prompt ${index + 1} up`}
                data-keeps-keyboard
                onClick={() => void change({ kind: "move", id: item.id, up: true })}
              >
                <ArrowUpIcon />
                Up
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="min-h-8 pointer-coarse:min-h-11"
                disabled={disabled || index === count - 1}
                aria-label={`Move queued prompt ${index + 1} down`}
                data-keeps-keyboard
                onClick={() => void change({ kind: "move", id: item.id, up: false })}
              >
                <ArrowDownIcon />
                Down
              </Button>
            </>
          )}
          {actions.admissions.map((admission) => (
            <Button
              key={admission}
              type="button"
              variant="ghost"
              size="sm"
              className="min-h-8 pointer-coarse:min-h-11"
              disabled={disabled}
              data-keeps-keyboard
              onClick={() => void change({ kind: "admission", id: item.id, admission })}
            >
              {ADMISSION_ACTIONS[admission]}
            </Button>
          ))}
        </div>
      )}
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
          <p className="text-xs text-muted-foreground">Attachments are kept. This prompt can start while you edit.</p>
          <div className="flex gap-2">
            <Button
              type="button"
              size="sm"
              className="min-h-8 pointer-coarse:min-h-11"
              disabled={disabled || !edit.trim()}
              onClick={async () => {
                setSaving(true)
                if (await change({ kind: "edit", id: item.id, prompt: [{ type: "text", text: edit }] })) setEdit(null)
                setSaving(false)
              }}
            >
              Save queued prompt
            </Button>
            <Button type="button" variant="ghost" size="sm" className="min-h-8 pointer-coarse:min-h-11" disabled={saving} onClick={() => setEdit(null)}>
              Cancel
            </Button>
          </div>
        </div>
      )}
    </li>
  )
}

/** The session's queue, as the TUI shows it: every lane, who queued each
 * prompt, and the delivery mode. Each change names the revision it was made
 * against, so one that crossed another shows the latest and says so. */
export function OwnerQueue({ sessionId }: { sessionId: string }) {
  const queue = useApp((state) => controlsOf(state, sessionId).queue)
  const notice = useApp((state) => controlsOf(state, sessionId).queueNotice)
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const changeOwnerQueue = useApp((state) => state.changeOwnerQueue)
  if (queue === null || (queue.items.length === 0 && notice === null)) return null
  async function change(change: OwnerQueueChange): Promise<boolean> {
    try {
      return await changeOwnerQueue(sessionId, change)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : CHANGE_FAILED)
      return false
    }
  }
  return (
    <section className="mx-auto w-full max-w-[46rem] space-y-1 px-3 pt-2 pb-1" aria-label="Prompt queue">
      <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
        <span>{queue.items.length} queued</span>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="min-h-8 text-xs pointer-coarse:min-h-11"
          disabled={!ready}
          title={DELIVERY_TIPS[queue.delivery]}
          data-keeps-keyboard
          onClick={() => void change({ kind: "delivery", delivery: otherDelivery(queue.delivery) })}
        >
          Mode: {DELIVERY_NAMES[queue.delivery]}
        </Button>
      </div>
      {notice !== null && (
        <p className="text-xs text-muted-foreground" role="status" data-testid="queue-notice">
          {notice}
        </p>
      )}
      <ol className="max-h-60 space-y-1 overflow-y-auto overscroll-contain">
        {queue.items.map((item, index) => (
          <OwnerQueueRow key={item.id} item={item} index={index} count={queue.items.length} ready={ready} change={change} />
        ))}
      </ol>
    </section>
  )
}
