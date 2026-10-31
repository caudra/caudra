import { PencilIcon, XIcon } from "lucide-react"
import { toast } from "sonner"

import { MAX_TEXT_BYTES, promptLabel } from "@/composer/draft"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { useApp, type QueuedPrompt } from "@/store"

const NO_QUEUE: QueuedPrompt[] = []

function QueueItem({ sessionId, item }: { sessionId: string; item: QueuedPrompt }) {
  const remove = useApp((state) => state.removeQueued)
  const edit = useApp((state) => state.editQueued)
  const setEdit = useApp((state) => state.setQueuedEdit)
  const text = item.editText
  const setText = (text: string | null) => setEdit(sessionId, item.id, text)
  return (
    <li className="flex items-center gap-2 border-t px-3 py-1 first:border-t-0" data-testid="queued-prompt">
      {text === null ? (
        <>
          <p className="min-w-0 flex-1 truncate text-sm">{promptLabel(item.draft)}</p>
          <Button
            type="button"
            variant="ghost"
            className="size-11"
            aria-label="Edit queued prompt"
            onClick={() => setText(item.draft.text)}
          >
            <PencilIcon />
          </Button>
        </>
      ) : (
        <form
          className="flex min-w-0 flex-1 items-end gap-2"
          onSubmit={(event) => {
            event.preventDefault()
            if (!edit(sessionId, item.id, text))
              toast.error("Keep a message or an attachment, within the text limit.")
          }}
        >
          <Textarea
            aria-label="Queued message"
            maxLength={MAX_TEXT_BYTES}
            value={text}
            onChange={(event) => setText(event.target.value)}
            className="min-h-11"
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault()
                setText(null)
              }
            }}
          />
          <Button type="submit" className="h-11">
            Save
          </Button>
          <Button type="button" variant="ghost" className="h-11" onClick={() => setText(null)}>
            Cancel
          </Button>
        </form>
      )}
      <Button
        type="button"
        variant="ghost"
        className="size-11 shrink-0"
        aria-label="Remove queued prompt"
        onClick={() => remove(sessionId, item.id)}
      >
        <XIcon />
      </Button>
    </li>
  )
}

export function PromptQueue({ sessionId }: { sessionId: string }) {
  const queue = useApp((state) => state.queuedPrompts[sessionId] ?? NO_QUEUE)
  const paused = useApp((state) => state.pausedQueues[sessionId])
  const resume = useApp((state) => state.resumeQueue)
  if (!queue.length) return null
  return (
    <section className="border-b bg-muted/40" aria-label="Queued prompts">
      <div className="flex items-center justify-between px-3 pt-2">
        <p className="text-xs text-muted-foreground">
          {paused
            ? "Queue paused. Prompts stay in this tab."
            : "Queued in this tab · Keep it open to send after this turn."}
        </p>
        {paused && (
          <Button type="button" variant="outline" className="h-11" onClick={() => resume(sessionId)}>
            Resume queue
          </Button>
        )}
      </div>
      <ul className="max-h-40 overflow-y-auto overscroll-contain">
        {queue.map((item) => (
          <QueueItem key={item.id} sessionId={sessionId} item={item} />
        ))}
      </ul>
    </section>
  )
}
