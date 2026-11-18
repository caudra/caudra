import { XIcon } from "lucide-react"
import { Button } from "#web/components/ui/button"
import { controlsOf, useApp } from "@/store"

/** What the owner warned of when it forked this session, until dismissed. */
export function ForkWarning({ sessionId }: { sessionId: string }) {
  const warning = useApp((state) => controlsOf(state, sessionId).forkWarning)
  const patchControls = useApp((state) => state.patchControls)
  if (warning === null) return null
  return (
    <div className="flex items-start gap-2 px-3 pt-2 text-xs" role="status" data-testid="fork-warning">
      <p className="min-w-0 flex-1 text-muted-foreground">{warning}</p>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-11 shrink-0"
        aria-label="Dismiss fork warning"
        onClick={() => patchControls(sessionId, { forkWarning: null })}
      >
        <XIcon />
      </Button>
    </div>
  )
}
