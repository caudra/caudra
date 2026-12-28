import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { CopyIcon, LoaderCircleIcon, RotateCcwIcon, Trash2Icon } from "lucide-react"
import { toast } from "sonner"

import type { Computer, ComputerRefusal, Lifecycle } from "@/computers/api"
import {
  CLONE_ACTION,
  CLONE_DETAIL,
  CLONE_UNSUPPORTED,
  clonedText,
  cloneTitle,
  copiedText,
  COPIED,
  COPY_KEEPS_GOING,
  COPY_NAME,
  COPY_OFFLINE,
  copyBefore,
  copyCost,
  COPYING,
  copyName,
  DISCARD_COPY,
  discardCopyDetail,
  discardCopyTitle,
  keepDetail,
  keepTitle,
  launchesOf,
  NOT_COPIED,
  NOT_COPIED_DETAIL,
  pendingCloneText,
  RETRY_COPY,
  STOP_AND_CLONE,
  STOP_AND_KEEP,
  stopsFirst,
} from "@/computers/launches"
import { leftText, nextVersion, runningVersion, templateOf, templatesOf, versionText } from "@/computers/templates"
import { isUp } from "@/computers/text"
import { useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useClock } from "#web/hooks/use-now"
import { useHeld, useNewHome } from "#web/spaces/page-scope"
import { CANCEL, NAME_HINT } from "./create-dialog"
import { sentence } from "./parts"
import { SaveFilesDialog } from "./save-files-dialog"

/** The dialogs a computer's menu opens to keep what is in it: a clone, a kept copy of a disposable, or saved files. */
export type KeepDialog = "clone" | "keep" | "save"

/** The template version a linked computer runs, as "web-dev v2", which its copy keeps. */
function useLinkedFrom(node: NodeId, computer: Computer): string | null {
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const { lifecycle } = computer
  const template = templateOf(computer, templatesOf(catalog))
  if (lifecycle?.kind !== "linked" || !template) return null
  const version = runningVersion(lifecycle, template) ?? nextVersion(lifecycle, template)
  return version === null ? template.name : `${template.name} ${versionText(version)}`
}

/** Copies `computer` into a new independent computer, stopping it first while it runs. As `keep`, it keeps a disposable
 * computer, which the node deletes once the copy is ready. Says what the copy holds and leaves out, where it runs and what
 * it costs, of the computer as it was when the dialog opened, which is the boot it copies. The copy goes to the space of
 * the computer unless the person picks another. It may go on after the dialog closes, and a refusal then shows as a
 * toast. */
export function CopyDialog({ node, computer: listed, keep, close }: { node: NodeId; computer: Computer; keep: boolean; close: () => void }) {
  const [computer] = useState(listed)
  const original = useHeld().itemOf("computer", computer.id)?.home
  const home = useNewHome({ node, original })
  const id = useId()
  const returnFocus = useFocusReturn(true)
  useWatchTemplates(node)
  const launches = useApp((state) => launchesOf(nodeComputers(state, node).templates))
  const read = useApp((state) => nodeComputers(state, node).templates !== null)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const launch = useApp((state) => state.launchComputer)
  const from = useLinkedFrom(node, computer)
  const [name, setName] = useState(() => copyName(computer.name))
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ComputerRefusal | null>(null)
  const open = useRef(true)
  useEffect(() => {
    open.current = true
    return () => {
      open.current = false
    }
  }, [])
  const deadline = computer.lifecycle?.deadline_ms ?? null
  const left = useClock((now) => (deadline === null ? "" : leftText(deadline, now)))
  const { lifecycle } = computer
  const kind = lifecycle?.kind ?? "independent"
  const running = isUp(computer)
  const ready = !busy && !home.gone && launches && lifecycle !== null && lifecycle !== undefined && name.trim() !== ""
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready || !lifecycle) return
    const copy = name.trim()
    setBusy(true)
    setFailure(null)
    const answer = await launch(node, { action: "clone", source: computer.id, boot: lifecycle.boot, revision: lifecycle.revision, name: copy, stop: running, space: home.space })
    setBusy(false)
    if (isComputerRefusal(answer)) {
      if (open.current) setFailure(answer)
      else toast.error(sentence(answer.error))
      return
    }
    toast.success(clonedText(answer?.name ?? copy, computer.name, keep))
    if (open.current) close()
  }
  const confirm = keep ? STOP_AND_KEEP : running ? STOP_AND_CLONE : CLONE_ACTION
  return (
    <Dialog open onOpenChange={(next) => { if (!next) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid={keep ? "keep-dialog" : "clone-dialog"}>
        <DialogHeader>
          <DialogTitle>{keep ? keepTitle(computer.name) : cloneTitle(computer.name)}</DialogTitle>
          <DialogDescription>{keep ? keepDetail(computer.name) : CLONE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)} noValidate>
          <DialogBody className="flex flex-col gap-3">
            {read && !launches && <Notice tone="warning" data-testid="copy-unsupported">{CLONE_UNSUPPORTED}</Notice>}
            {running && !keep && <Notice tone="warning" data-testid="copy-stops">{stopsFirst(computer.name, kind)}</Notice>}
            {keep && deadline !== null && <Notice tone="info">{copyBefore(computer.name, deadline, left)}</Notice>}
            <DetailList>
              <DetailRow name={COPIED}>{copiedText(kind, from)}</DetailRow>
              <DetailRow name={NOT_COPIED}>{NOT_COPIED_DETAIL}</DetailRow>
            </DetailList>
            {original !== undefined && home.field}
            <Field id={`${id}-name`} label={COPY_NAME} hint={NAME_HINT} problem={null}>
              <Input id={`${id}-name`} autoFocus value={name} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} aria-describedby={`${id}-name-hint`} onChange={(event) => setName(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="copy-name" />
            </Field>
            <p className="text-xs text-muted-foreground">{`${COPY_OFFLINE} ${copyCost(computer.disk_gib + (computer.home_gib ?? 0), machine)}`}</p>
            {busy && <p role="status" className="text-xs text-muted-foreground">{COPY_KEEPS_GOING}</p>}
            {failure && <Notice tone="danger" role="alert" data-testid="copy-failed"><ServerText message={sentence(failure.error)} /></Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="copy-confirm">
              {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <CopyIcon aria-hidden />}
              {busy ? COPYING : confirm}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}

/** The dialog `open` names for `computer`, none while it names none. */
export function KeepDialogs({ node, computer, open, close }: { node: NodeId; computer: Computer; open: KeepDialog | null; close: () => void }) {
  if (open === "save") return <SaveFilesDialog node={node} computer={computer} close={close} />
  if (open === null) return null
  return <CopyDialog node={node} computer={computer} keep={open === "keep"} close={close} />
}

/** The source of a copy that did not finish, as listed when the person acted on it. */
interface Settled {
  id: string
  lifecycle: Lifecycle
}

/** A copy of `computer` that did not finish, while this page is not making it: until when a disposable source waits, and
 * trying again or discarding the copy after asking, which settles the copy as it was when asked. */
export function PendingCopyNotice({ node, computer, className }: { node: NodeId; computer: Computer; className?: string }) {
  const launch = useApp((state) => state.launchComputer)
  const copying = useApp((state) => (state.copyingComputers[node] ?? []).includes(computer.id))
  const [busy, setBusy] = useState(false)
  const [reviewed, setReviewed] = useState<Settled | null>(null)
  const deadline = computer.lifecycle?.deadline_ms ?? null
  const left = useClock((now) => (deadline === null ? "" : leftText(deadline, now)))
  const pending = computer.lifecycle?.pending_clone
  const lifecycle = computer.lifecycle
  if (!pending || !lifecycle || copying) return null
  const listed: Settled = { id: computer.id, lifecycle }
  const settle = async (action: "retry_clone" | "discard_clone", { id, lifecycle }: Settled) => {
    setBusy(true)
    const answer = await launch(node, { action, source: id, revision: lifecycle.revision })
    setBusy(false)
    if (isComputerRefusal(answer)) toast.error(sentence(answer.error))
    else if (answer) toast.success(clonedText(answer.name, computer.name, lifecycle.kind === "disposable"))
  }
  return (
    <div className={className}>
    <Notice
      tone="warning"
      role="alert"
      action={
        <>
          <Button size="xs" variant="outline" disabled={busy} aria-busy={busy} className="pointer-coarse:min-h-11" onClick={() => void settle("retry_clone", listed)} data-testid="copy-retry">
            {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <RotateCcwIcon aria-hidden />}
            {RETRY_COPY}
          </Button>
          <ConfirmAction title={discardCopyTitle(pending.name)} detail={discardCopyDetail(lifecycle.kind, computer.name)} confirm={DISCARD_COPY} open={reviewed !== null} onOpenChange={(open) => setReviewed(open ? listed : null)} onConfirm={() => { if (reviewed) void settle("discard_clone", reviewed) }} testId="copy-discard-confirm">
            <Button size="xs" variant="outline" disabled={busy} className="pointer-coarse:min-h-11" data-testid="copy-discard">
              <Trash2Icon aria-hidden />
              {DISCARD_COPY}
            </Button>
          </ConfirmAction>
        </>
      }
      data-testid="copy-pending"
    >
      {pendingCloneText(pending.name, computer.name, deadline, left)}
    </Notice>
    </div>
  )
}
