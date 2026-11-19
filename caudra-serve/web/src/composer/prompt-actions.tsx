import { useState } from "react"
import { toast } from "sonner"

import { RETRY_FEATURE } from "@/acp/composer"
import { UNREVERT_FEATURE, restoreText, type RevertAnchor } from "@/acp/controls"
import { actionFailed } from "#web/sessions/session-row"
import { EDIT_FAILED, EDIT_PROMPT, EDIT_PROMPT_TEXT, EDIT_PROMPT_TITLE, idle, RESTORE_LABEL, RETRY_FAILED, REVERT_LABEL, revertText, revertTitle, UNDO_LABEL } from "@/chat/row-actions"
import { lastPrompt, PROMPT_KEY } from "@/chat/turns"
import { RESTORE_MODES } from "@/controls/model"
import { SaidLine, SELECT_STYLE } from "#web/controls/parts"
import { useControl } from "@/headless/use-control"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { sessionFeatures, useApp } from "@/store"
import type { RestoreMode } from "@/store/controls"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { COPY_SKIP } from "#web/chat/selection-markdown"

export function fromText(label: string): string {
  return `From ${label}`
}

/** Who sent this prompt, when another controller of the session sent it. */
export function PromptAttribution({ sessionId, messageKey }: { sessionId: string; messageKey: string }) {
  const label = useApp((state) => state.attributions[sessionId]?.[messageKey.slice(PROMPT_KEY.length)])
  if (label === undefined || !messageKey.startsWith(PROMPT_KEY)) return null
  return (
    <p className="text-xs text-muted-foreground" data-testid="prompt-from" {...{ [COPY_SKIP]: true }}>
      {fromText(label)}
    </p>
  )
}

interface DialogProps {
  sessionId: string
  messageKey: string
  open: boolean
  onOpenChange: (open: boolean) => void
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
          <DialogTitle>{EDIT_PROMPT_TITLE}</DialogTitle>
          <DialogDescription>{EDIT_PROMPT_TEXT}</DialogDescription>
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
                await rewind(sessionId, messageKey.slice(PROMPT_KEY.length))
                onOpenChange(false)
                requestAnimationFrame(() =>
                  moveKeyboardTo(document.querySelector<HTMLTextAreaElement>(`[data-testid="chat"][data-session-id="${CSS.escape(sessionId)}"] [data-testid="prompt"]`))
                )
              } catch (error) {
                toast.error(error instanceof Error ? error.message : EDIT_FAILED)
              } finally {
                setPending(false)
              }
            }}
          >
            {EDIT_PROMPT}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export function RevertRowDialog({ sessionId, at, open, onOpenChange }: Omit<DialogProps, "messageKey"> & { at: RevertAnchor }) {
  const ready = useApp((state) => idle(state, sessionId))
  const revert = useApp((state) => state.revert)
  const unrevert = useApp((state) => state.unrevert)
  const canUndo = useApp((state) => sessionFeatures(state, sessionId).includes(UNREVERT_FEATURE))
  const [mode, setMode] = useState<RestoreMode>("both")
  const before = "role" in at && at.role === "user"
  const { said, pending, run } = useControl()
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{revertTitle(before)}</DialogTitle>
          <DialogDescription>{revertText(before, canUndo)}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-4">
          <select className={SELECT_STYLE} aria-label={RESTORE_LABEL} value={mode} onChange={(event) => setMode(event.target.value as RestoreMode)}>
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
            onClick={() => void run(async () => {
              const status = await revert(sessionId, at, mode)
              const text = restoreText(status)
              if (status === "applied" || status === "rewound") {
                toast.success(text, { action: canUndo ? { label: UNDO_LABEL, onClick: () => {
                  void unrevert(sessionId).then((result) => toast.success(result)).catch(actionFailed)
                } } : undefined })
                onOpenChange(false)
              }
              return text
            })}
          >
            {REVERT_LABEL}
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
      toast.error(error instanceof Error ? error.message : RETRY_FAILED)
    } finally {
      setPending(false)
    }
  }
  return { shown: last, supported, ready: supported && ready && !pending, retry }
}
