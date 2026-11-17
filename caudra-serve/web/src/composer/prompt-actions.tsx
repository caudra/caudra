import { useState } from "react"
import { toast } from "sonner"

import { RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_FEATURE } from "@/acp/controls"
import { lastPrompt } from "@/chat/turns"
import { RESTORE_MODES } from "@/controls/model"
import { SaidLine, SELECT_STYLE, useControl } from "@/controls/parts"
import { Button } from "@/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { chatOpenFor, sessionFeatures, useApp, withheld, type AppState } from "@/store"
import type { RestoreMode } from "@/store/controls"
import { moveKeyboardTo } from "@/lib/soft-keyboard"

const USER_KEY = "user:"

export function fromText(label: string): string {
  return `From ${label}`
}

/** Who sent this prompt, when another controller of the session sent it. */
export function PromptAttribution({ sessionId, messageKey }: { sessionId: string; messageKey: string }) {
  const label = useApp((state) => state.attributions[sessionId]?.[messageKey.slice(USER_KEY.length)])
  if (label === undefined || !messageKey.startsWith(USER_KEY)) return null
  return (
    <p className="text-xs text-muted-foreground" data-testid="prompt-from">
      {fromText(label)}
    </p>
  )
}

/** Whether the session is open here, current, and waiting for nothing. */
function idle(state: AppState, sessionId: string): boolean {
  const session = state.sessions[sessionId]
  return chatOpenFor(state, sessionId) && session?.readiness === "ready" && session.turn === null && session.asks.length === 0
}

interface DialogProps {
  sessionId: string
  messageKey: string
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** Whether a prompt can be edited: never where the server withholds rewind. */
export function usePromptEdit(sessionId: string, messageKey: string): { shown: boolean; ready: boolean } {
  const ready = useApp((state) => idle(state, sessionId))
  const hidden = useApp((state) => withheld(state, sessionId, REWIND_FEATURE))
  return { shown: !hidden && messageKey.startsWith(USER_KEY), ready }
}

export function EditPromptDialog({ sessionId, messageKey, open, onOpenChange }: DialogProps) {
  const rewind = useApp((state) => state.rewindPrompt)
  const ready = useApp((state) => idle(state, sessionId))
  const [pending, setPending] = useState(false)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        onCloseAutoFocus={(event) => {
          if (pending) event.preventDefault()
        }}
      >
        <DialogHeader>
          <DialogTitle>Edit this prompt?</DialogTitle>
          <DialogDescription>
            This removes the prompt and everything after it from the conversation in every tab. It replaces your
            current draft. Files are not reverted.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" className="min-h-11" disabled={pending} onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            className="min-h-11"
            disabled={pending || !ready}
            onClick={async () => {
              setPending(true)
              try {
                await rewind(sessionId, messageKey.slice(USER_KEY.length))
                onOpenChange(false)
                requestAnimationFrame(() =>
                  moveKeyboardTo(document.querySelector<HTMLTextAreaElement>(`[data-testid="chat"][data-session-id="${CSS.escape(sessionId)}"] [data-testid="prompt"]`))
                )
              } catch (error) {
                toast.error(error instanceof Error ? error.message : "Could not edit this prompt.")
              } finally {
                setPending(false)
              }
            }}
          >
            Edit prompt
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** Whether the session can be reverted to before a prompt. */
export function usePromptRevert(sessionId: string, messageKey: string): { shown: boolean; ready: boolean } {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(REVERT_FEATURE))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  return { shown: supported && messageKey.startsWith(USER_KEY), ready }
}

/** Reverts the session to before this prompt, in the restore mode picked:
 * the conversation, the files, or both, as the TUI's revert does. */
export function RevertPromptDialog({ sessionId, messageKey, open, onOpenChange }: DialogProps) {
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const revert = useApp((state) => state.revert)
  const [mode, setMode] = useState<RestoreMode>("both")
  const { said, pending, run } = useControl()
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Revert to before this prompt?</DialogTitle>
          <DialogDescription>
            This restores the conversation, the files, or both to how they were before this prompt, in every tab. Controls
            can undo it.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-4">
          <select className={SELECT_STYLE} aria-label="Restore" value={mode} onChange={(event) => setMode(event.target.value as RestoreMode)}>
            {Object.entries(RESTORE_MODES).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
          <SaidLine said={said} />
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" className="min-h-11" disabled={pending} onClick={() => onOpenChange(false)}>
            Close
          </Button>
          <Button
            className="min-h-11"
            disabled={pending || !ready}
            onClick={() => void run(() => revert(sessionId, messageKey.slice(USER_KEY.length), mode))}
          >
            Revert
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** Retrying the session's last prompt, which only the last prompt offers. */
export function usePromptRetry(sessionId: string, messageKey: string) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(RETRY_FEATURE))
  const last = useApp((state) => {
    const session = state.sessions[sessionId]
    return session !== undefined && lastPrompt(session.turns) === messageKey
  })
  const ready = useApp((state) => idle(state, sessionId))
  const retryPrompt = useApp((state) => state.retryPrompt)
  const [pending, setPending] = useState(false)
  const retry = async () => {
    setPending(true)
    try {
      await retryPrompt(sessionId)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : "Could not retry this prompt.")
    } finally {
      setPending(false)
    }
  }
  return { shown: last, supported, ready: supported && ready && !pending, retry }
}
