import { useEffect, useId, useRef, useState, type ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, XIcon, type LucideIcon } from "lucide-react"
import { toast } from "sonner"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useDebounced } from "#web/hooks/use-debounced"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { BusyIcon } from "#web/memory/busy-icon"
import { editFailure } from "#web/spaces/saved"
import { Refused } from "@/lib/api"
import { GONE, refusedField, STALE, type SpaceEdit, type Written } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import { affectedText, andMore, CANCEL, LINKED_SESSIONS, MACHINES_STOP, removesEntry, SPACE_CHANGED, TRY_AGAIN, WHO_THIS_AFFECTS } from "@/spaces/text"
import { remoteMachines, SIGNED_OUT, useApp } from "@/store"

export const PREVIEW_DELAY_MS = 300
const MOST_AFFECTED = 10
const SERVER_ERROR = 500

interface Failure {
  message: string
  /** The field of the edit that the server does not take, null when it refused the whole of it. */
  field: string | null
  /** The status of the answer, null when no server gave one. */
  status: number | null
}

/** Whether the same request may still go through: no server answered it, the server failed, or it knows newer spaces that
 * the page has yet to read. */
const mayPassLater = ({ status }: Failure) => status === null || status === STALE || status >= SERVER_ERROR

export interface ReviewedEdit {
  /** What the edit does, as the newest preview says. An older draft's while `busy`. */
  written: Written | null
  /** Whether a preview or the save is on its way. */
  busy: boolean
  /** Whether the preview of this very draft is back, so it can be saved. */
  ready: boolean
  saving: boolean
  /** Whether what the edit replaces changed since the dialog opened. */
  changed: boolean
  failure: Failure | null
  save: () => Promise<void>
  retry: () => void
}

/** Whether the user picked what `edit` moves or shares from the items that the page lists beside the spaces. */
const picksItems = (edit: SpaceEdit | null) => edit?.kind === "hold" || (edit?.kind === "create" && (edit.space.projects ?? []).length > 0)

/**
 * Previews `edit` a moment after its last change, and saves it once the preview of that very draft is back. Null is a
 * draft with nothing to save. Callers build `edit` from the spaces in the store, so a change elsewhere makes it anew
 * and it is previewed again. `onSaved` says that it was saved. `leave` closes the dialog after that, unless the user went
 * elsewhere meanwhile. `base` is what the edit replaces: the user is told when that changed.
 */
export function useReviewedEdit(edit: SpaceEdit | null, onSaved: (written: Written) => void, leave: (written: Written) => void, base?: unknown): ReviewedEdit {
  const client = useApp((state) => state.spacesClient)
  const ofItems = picksItems(edit)
  // Each list is read by itself and can fail to load, so the older one says what the user saw.
  const revision = useApp(({ spaces, spaceItems }) => (ofItems && spaces && spaceItems && spaceItems.revision < spaces.revision ? spaceItems : spaces)?.revision)
  const reread = useApp((state) => state.refreshSpaces)
  const rereadItems = useApp((state) => state.refreshSpaceItems)
  const checkSignIn = useApp((state) => state.refresh)
  const [opened] = useState(() => JSON.stringify(base))
  const [attempt, setAttempt] = useState(0)
  const [answer, setAnswer] = useState<{ draft: string; written: Written } | null>(null)
  const [failed, setFailed] = useState<{ draft: string; failure: Failure } | null>(null)
  const [saving, setSaving] = useState(false)
  const [conflict, setConflict] = useState(false)
  const draft = edit === null || revision === undefined ? null : JSON.stringify({ edit, revision, attempt })
  const settled = useDebounced(saving ? null : draft, PREVIEW_DELAY_MS)
  const open = useRef(false)
  useEffect(() => {
    open.current = true
    return () => { open.current = false }
  }, [])

  async function refused(error: unknown, draft: string) {
    const refusal = error instanceof Refused ? error : null
    const status = refusal && refusal.status
    const fail = (message: string) => setFailed({ draft, failure: { message, field: refusal && refusedField(refusal), status } })
    const message = editFailure(error, async () => {
      await checkSignIn()
      // The sign-in page has closed the dialog by now, unless another window signed in again.
      fail(SIGNED_OUT)
    })
    if (message === null) return
    if (!open.current) toast.error(message)
    if (status === GONE || status === STALE) await Promise.all([reread(), ofItems && rereadItems()])
    fail(message)
  }

  useEffect(() => {
    if (settled === null) return
    let current = true
    const asked = JSON.parse(settled) as { edit: SpaceEdit; revision: number }
    client.write(asked.edit, { revision: asked.revision, preview: true }).then(
      (written) => { if (current) setAnswer({ draft: settled, written }) },
      (error: unknown) => { if (current) void refused(error, settled) },
    )
    return () => { current = false }
  }, [settled])

  const previewed = answer !== null && answer.draft === draft
  // Without the space it chose there is no draft, but the dialog still says why.
  const failure = failed !== null && (failed.draft === draft || (draft === null && failed.failure.status === GONE)) ? failed.failure : null
  const busy = saving || (draft !== null && !previewed && failure === null)

  const save = async () => {
    if (saving || !previewed || edit === null) return
    setSaving(true)
    setFailed(null)
    try {
      const written = await client.write(edit, { revision: answer.written.revision, preview: false })
      await reread()
      onSaved(written)
      if (open.current) leave(written)
    } catch (error) {
      await refused(error, answer.draft)
      if (error instanceof Refused && error.status === STALE) setConflict(true)
      setSaving(false)
    }
  }

  return {
    written: previewed || (busy && draft !== null) ? (answer?.written ?? null) : null,
    busy,
    ready: previewed && !saving,
    saving,
    changed: !saving && failure?.status !== STALE && (conflict || JSON.stringify(base) !== opened),
    failure,
    save,
    retry: () => setAttempt(attempt + 1),
  }
}

/** What the server said of `field`, for the control that edits it. */
export function problemAt({ failure }: ReviewedEdit, field: string): string | null {
  return failure?.field === field ? failure.message : null
}

interface ChangesProps {
  review: ReviewedEdit
  /** What to say when no open session of this machine loses anything. */
  quiet?: string
  /** For an edit that no session can lose anything by, such as a new name. */
  harmless?: boolean
  /** What the edit allows, so that an entry of just this name goes without a word. */
  item?: string
}

/** What a reviewed edit does to the open sessions, and what else to know before it is saved. */
export function ReviewedChanges({ review: { written, busy }, quiet, harmless = false, item }: ChangesProps) {
  const id = useId()
  const view = useApp((state) => state.spaces)
  const linked = useApp((state) => remoteMachines(state).length > 0) && !harmless
  const { affected = [], removed = [], warnings = [], machines = [] } = written ?? {}
  const others = removed.filter((entry) => entry !== item)
  const told = written !== null && (affected.length > 0 || quiet !== undefined || linked)
  return (
    <div role="status" className={cn("flex flex-col gap-3 text-xs transition-opacity motion-reduce:transition-none", busy && "opacity-60")} data-testid="space-review">
      {told && (
        <section aria-labelledby={id} className="flex flex-col gap-1.5">
          <h3 id={id} className="text-sm font-medium">{WHO_THIS_AFFECTS}</h3>
          {affected.length === 0 && quiet !== undefined && <p className="text-muted-foreground">{quiet}</p>}
          {affected.length > 0 && (
            <ul className="flex max-h-36 flex-col gap-1 overflow-y-auto rounded-lg border px-2.5 py-2" data-testid="space-review-affected">
              {affected.slice(0, MOST_AFFECTED).map((session) => (
                <li key={session.session} className="wrap-anywhere">{affectedText(session, view !== null && divided(view) ? spaceOf(view, session.space)?.path : undefined)}</li>
              ))}
              {affected.length > MOST_AFFECTED && <li className="text-muted-foreground">{andMore(affected.length - MOST_AFFECTED)}</li>}
            </ul>
          )}
          {linked && <p className="text-muted-foreground">{LINKED_SESSIONS}</p>}
        </section>
      )}
      {others.length > 0 && <Notice tone="warning" data-testid="space-review-removed">{others.map((entry) => <p key={entry}>{removesEntry(entry)}</p>)}</Notice>}
      {warnings.length > 0 && <Notice tone="warning" data-testid="space-review-warnings">{warnings.map((warning) => <p key={warning}>{warning}</p>)}</Notice>}
      {machines.length > 0 && (
        <Notice tone="warning" data-testid="space-review-machines">
          <p>{MACHINES_STOP}</p>
          <ul className="flex list-disc flex-col gap-1 pl-4">{machines.map(({ node, blocked }) => <li key={node}>{blocked}</li>)}</ul>
        </Notice>
      )}
    </div>
  )
}

interface ReviewedDialogProps extends ChangesProps {
  title: string
  detail?: string
  /** What the button that saves says and shows. */
  action: string
  icon?: LucideIcon
  destructive?: boolean
  /** The fields of the edit whose controls show their own problem. */
  fields?: string[]
  /** For an editor with much in it. A phone shows it at full height and a larger screen from the top down, so it stays
   * still while its content grows and shrinks. Room for
   * the first line of the review is kept free there, so the buttons stay where they are. The editor
   * gives way to the review until three rows of it are left, then the review does. A phone and a low window scroll both as one. */
  fill?: boolean
  /** What stays in sight below the editor while that scrolls. */
  below?: ReactNode
  close: () => void
  testId: string
  children?: ReactNode
}

/** The one dialog every change of the spaces goes through: what to change, who that affects, and the button that saves. */
export function ReviewedDialog({ title, detail, action, icon = CheckIcon, destructive = false, review, quiet, harmless, item, fields = [], fill = false, below, close, testId, children }: ReviewedDialogProps) {
  const returnFocus = useFocusReturn(true)
  const { failure } = review
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !review.saving) close() }}>
      <DialogContent className={cn("sm:max-w-lg", fill && "max-sm:h-[calc(100dvh-2rem)] sm:top-[5dvh] sm:max-h-[90dvh] sm:translate-y-0")} onCloseAutoFocus={returnFocus} {...(detail === undefined && { "aria-describedby": undefined })} data-testid={testId}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {detail !== undefined && <DialogDescription>{detail}</DialogDescription>}
        </DialogHeader>
        <DialogForm noValidate onSubmit={(event) => { event.preventDefault(); if (review.ready) void review.save() }}>
          <div className={cn("contents", fill && "tight:-mx-4 tight:-my-1 tight:flex tight:min-h-0 tight:flex-1 tight:flex-col tight:gap-4 tight:overflow-y-auto tight:px-4 tight:py-1")}>
          {children && <DialogBody className={cn("flex flex-col gap-4 *:shrink-0", fill && "min-h-33 shrink-999 tight:m-0 tight:flex-none tight:overflow-visible tight:p-0")}>{children}</DialogBody>}
          <div className={cn("-mt-4 flex max-h-[40dvh] min-h-0 flex-col overflow-y-auto *:not-empty:mt-4", fill && "tight:max-h-none tight:shrink-0 tight:overflow-visible")}>
            {below}
            {review.changed && <Notice tone="warning" role="alert" data-testid="space-changed">{SPACE_CHANGED}</Notice>}
            {failure !== null && !fields.includes(failure.field ?? "") && (
              <Notice
                tone="danger"
                role="alert"
                data-testid="space-edit-failed"
                action={mayPassLater(failure) && <Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={review.retry}>{TRY_AGAIN}</Button>}
              >
                {failure.message}
              </Notice>
            )}
            <ReviewedChanges review={review} quiet={quiet} harmless={harmless} item={item} />
          </div>
          {fill && review.written === null && <div aria-hidden className="-mt-4 h-14.5 min-h-0 shrink-999999" />}
          </div>
          <DialogFooter className={cn(fill && "max-sm:flex-row max-sm:*:flex-1")}>
            <Button type="button" variant="outline" className="pointer-coarse:min-h-11" disabled={review.saving} onClick={close}><XIcon aria-hidden />{CANCEL}</Button>
            <Button type="submit" variant={destructive ? "destructive" : "default"} className="pointer-coarse:min-h-11" disabled={!review.ready} aria-busy={review.busy} data-testid="space-edit-save">
              <BusyIcon busy={review.busy} icon={icon} />
              {action}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
