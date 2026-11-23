import { XIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { CANCEL_HELD, EDIT_HELD, MAY_HAVE_BEEN_SENT, RESEND_HELD, useHeldPrompts } from "@/headless/held-prompts"

/** The prompts that wait to go out, each with Edit and Cancel, or Resend and
 * Cancel for one that may have reached its session already. */
export function HeldPrompts({ sessionId }: { sessionId: string }) {
  const { entries, status, unsure, error, edit, cancel, resend } = useHeldPrompts(sessionId)
  if (entries.length === 0) return null
  return (
    <ul className="flex flex-col gap-1" data-testid="held-prompts">
      {error !== null && (
        <li className="text-xs text-destructive" role="alert">
          {error}
        </li>
      )}
      {entries.map((entry) => {
        const waits = unsure(entry)
        return (
          <li key={entry.messageId} className="flex items-center gap-2 rounded-md border border-dashed border-border px-3 py-1.5 text-sm">
            <div className="min-w-0 flex-1">
              <p className="truncate">{entry.text}</p>
              <p className="text-xs text-muted-foreground" role="status">{waits ? MAY_HAVE_BEEN_SENT : status}</p>
            </div>
            <Button type="button" variant="ghost" size="sm" onClick={() => (waits ? resend : edit)(entry.messageId)}>
              {waits ? RESEND_HELD : EDIT_HELD}
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              aria-label={CANCEL_HELD}
              title={CANCEL_HELD}
              onClick={() => cancel(entry.messageId)}
            >
              <XIcon aria-hidden />
            </Button>
          </li>
        )
      })}
    </ul>
  )
}
