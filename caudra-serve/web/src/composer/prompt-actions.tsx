import { useContext, useState } from "react"
import { toast } from "sonner"

import { NEWER_SERVER, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_FEATURE } from "@/acp/controls"
import { lastPrompt } from "@/chat/turns"
import { RESTORE_MODES } from "@/controls/model"
import { SaidLine, SELECT_STYLE, useControl } from "@/controls/parts"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogTitle, DialogTrigger } from "@/components/ui/dialog"
import { chatOpenFor, sessionFeatures, StoreContext, useApp, withheld } from "@/store"
import type { RestoreMode } from "@/store/controls"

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

export function EditPromptAction({ sessionId, messageKey }: { sessionId: string; messageKey: string }) {
  const store = useContext(StoreContext)!
  const rewind = useApp((state) => state.rewindPrompt)
  const ready = useApp(
    (state) =>
      chatOpenFor(state, sessionId) &&
      state.sessions[sessionId]?.readiness === "ready" &&
      state.sessions[sessionId]?.turn === null &&
      state.sessions[sessionId]?.asks.length === 0
  )
  const hidden = useApp((state) => withheld(state, sessionId, REWIND_FEATURE))
  const [open, setOpen] = useState(false)
  const [pending, setPending] = useState(false)
  if (hidden || !messageKey.startsWith("user:")) return null
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button
          size="sm"
          variant="ghost"
          className="mt-1 min-h-11 px-2 text-xs text-muted-foreground"
          disabled={!ready || pending}
          title="Edit this prompt. Files are not reverted."
        >
          Edit
        </Button>
      </DialogTrigger>
      <DialogContent
        onCloseAutoFocus={(event) => {
          if (pending) event.preventDefault()
        }}
      >
        <DialogTitle>Edit this prompt?</DialogTitle>
        <DialogDescription>
          This removes the prompt and everything after it from the conversation in every tab. It replaces your
          current draft. Files are not reverted.
        </DialogDescription>
        <div className="flex justify-end gap-2">
          <Button variant="outline" className="min-h-11" disabled={pending} onClick={() => setOpen(false)}>
            Cancel
          </Button>
          <Button
            className="min-h-11"
            disabled={pending || !ready}
            onClick={async () => {
              setPending(true)
              try {
                await rewind(sessionId, messageKey.slice("user:".length))
                setOpen(false)
                if (store.getState().activeSessionId === sessionId)
                  requestAnimationFrame(() =>
                    document.querySelector<HTMLTextAreaElement>('[data-testid="prompt"]')?.focus()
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
        </div>
      </DialogContent>
    </Dialog>
  )
}

/** Reverts the session to before this prompt, in the restore mode picked:
 * the conversation, the files, or both, as the TUI's revert does. */
export function RevertPromptAction({ sessionId, messageKey }: { sessionId: string; messageKey: string }) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(REVERT_FEATURE))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const revert = useApp((state) => state.revert)
  const [open, setOpen] = useState(false)
  const [mode, setMode] = useState<RestoreMode>("both")
  const { said, pending, run } = useControl()
  if (!supported || !messageKey.startsWith(USER_KEY)) return null
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button size="sm" variant="ghost" className="mt-1 min-h-11 px-2 text-xs text-muted-foreground" disabled={!ready}>
          Revert
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogTitle>Revert to before this prompt?</DialogTitle>
        <DialogDescription>
          This restores the conversation, the files, or both to how they were before this prompt, in every tab. Controls
          can undo it.
        </DialogDescription>
        <select className={SELECT_STYLE} aria-label="Restore" value={mode} onChange={(event) => setMode(event.target.value as RestoreMode)}>
          {Object.entries(RESTORE_MODES).map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
        <SaidLine said={said} />
        <div className="flex justify-end gap-2">
          <Button variant="outline" className="min-h-11" disabled={pending} onClick={() => setOpen(false)}>
            Close
          </Button>
          <Button
            className="min-h-11"
            disabled={pending || !ready}
            onClick={() => void run(() => revert(sessionId, messageKey.slice(USER_KEY.length), mode))}
          >
            Revert
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

export function RetryPromptAction({ sessionId, messageKey }: { sessionId: string; messageKey: string }) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(RETRY_FEATURE))
  const last = useApp((state) => {
    const session = state.sessions[sessionId]
    return session !== undefined && lastPrompt(session.turns) === messageKey
  })
  const ready = useApp(
    (state) =>
      chatOpenFor(state, sessionId) &&
      state.sessions[sessionId]?.readiness === "ready" &&
      state.sessions[sessionId]?.turn === null &&
      state.sessions[sessionId]?.asks.length === 0
  )
  const retry = useApp((state) => state.retryPrompt)
  const [pending, setPending] = useState(false)
  if (!last) return null
  return (
    <span title={supported ? "Retry the last prompt. Files are not reverted." : NEWER_SERVER}>
      <Button
        size="sm"
        variant="ghost"
        className="mt-1 min-h-11 px-2 text-xs text-muted-foreground"
        disabled={!supported || !ready || pending}
        aria-label={supported ? "Retry" : `Retry · ${NEWER_SERVER}`}
        onClick={async () => {
          setPending(true)
          try {
            await retry(sessionId)
          } catch (error) {
            toast.error(error instanceof Error ? error.message : "Could not retry this prompt.")
          } finally {
            setPending(false)
          }
        }}
      >
        Retry
      </Button>
    </span>
  )
}
