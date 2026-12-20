import { useState } from "react"
import { PencilRulerIcon, ShieldIcon, TimerIcon, Trash2Icon } from "lucide-react"
import { toast } from "sonner"

import type { Computer, Template } from "@/computers/api"
import { isRunning, STOP, STOP_DETAIL } from "@/computers/text"
import { ADMIN_TERMINAL, ADMIN_TERMINAL_DETAIL, DISCARD, DISCARD_DETAIL, DISCARD_PREVIEW, discardTitle, EDIT_TEMPLATE, editingText, endsAt, endsSoon, isPreview, kindOf, kindPill, leftText, nextVersion, resetDetail, sourceText, STOP_AND_RESET, templateOf, templatesOf } from "@/computers/templates"
import { useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { nodeComputers, useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useClock } from "#web/hooks/use-now"
import { useOpenAdminTerminal, useOpenTemplate } from "./address"
import { AdminPill } from "./admin-access"
import { sentence } from "./parts"

/** The template `computer` comes from, as `node` last answered. */
export function useTemplateOf(node: NodeId, computer: Pick<Computer, "id" | "lifecycle">): Template | undefined {
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  return templateOf(computer, templatesOf(catalog))
}

/** Whether `node` answered templates in this page's protocol, which an admin terminal needs. */
export function useTemplatesReady(node: NodeId): boolean {
  return useApp((state) => nodeComputers(state, node).templates?.state === "ready")
}

/** What stopping `computer` asks first: what a linked computer's next start resets, else that its disk stays. Null for
 * a preview, which ends instead of stopping. */
export function useStopConfirm(node: NodeId, computer: Computer | null | undefined): { detail: string; confirm: string } | null {
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const lifecycle = computer?.lifecycle
  if (lifecycle?.kind === "disposable") return null
  if (lifecycle?.kind === "linked") return { detail: resetDetail(nextVersion(lifecycle, computer ? templateOf(computer, templatesOf(catalog)) : undefined)), confirm: STOP_AND_RESET }
  return { detail: STOP_DETAIL, confirm: STOP }
}

/** How long a preview has left, read again each minute, a warning once it nears its end. Not announced as it ticks. */
function PreviewLeft({ deadline }: { deadline: number }) {
  const label = useClock((now) => leftText(deadline, now))
  const soon = useClock((now) => endsSoon(deadline, now))
  return <StatusPill size="sm" tone={soon ? "warn" : "muted"} icon={TimerIcon} label={label} ticks title={endsAt(deadline)} data-testid="computer-left" />
}

/** How `computer` relates to its template, how long a preview has left, and whether it restricts administrator access. */
export function KindPills({ node, computer }: { node: NodeId; computer: Computer }) {
  const template = useTemplateOf(node, computer)
  const pill = kindPill(computer, template)
  const deadline = computer.lifecycle?.deadline_ms ?? null
  return (
    <>
      {pill && <StatusPill size="sm" tone={pill.tone} label={pill.label} data-testid="computer-kind" data-kind={computer.lifecycle?.kind} />}
      {deadline !== null && <PreviewLeft deadline={deadline} />}
      <AdminPill computer={computer} />
    </>
  )
}

/** Opens a root shell in the running draft, once its node answered templates. */
function AdminTerminalButton({ node, computer }: { node: NodeId; computer: Computer }) {
  const ready = useTemplatesReady(node)
  const open = useOpenAdminTerminal()
  const [busy, setBusy] = useState(false)
  if (!ready || computer.lifecycle?.kind !== "draft" || !isRunning(computer)) return null
  const run = async () => {
    setBusy(true)
    const refused = await open(node, computer.name)
    setBusy(false)
    if (refused) toast.error(refused)
  }
  return (
    <Button size="xs" variant="outline" disabled={busy} aria-busy={busy} title={ADMIN_TERMINAL_DETAIL} className="pointer-coarse:min-h-11" onClick={() => void run()} data-testid="computer-admin-terminal">
      <ShieldIcon aria-hidden />
      {ADMIN_TERMINAL}
    </Button>
  )
}

/** What a draft edits, said where its computer shows, with the way to its template and to an admin terminal. */
export function DraftNotice({ node, computer, className, onTemplatePage }: { node: NodeId; computer: Computer; className?: string; onTemplatePage?: boolean }) {
  const template = useTemplateOf(node, computer)
  const openTemplate = useOpenTemplate()
  if (computer.lifecycle?.kind !== "draft") return null
  return (
    <Notice
      tone="info"
      className={className}
      action={
        <>
          <AdminTerminalButton node={node} computer={computer} />
          {template && !onTemplatePage && (
            <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => openTemplate(node, template.id)} data-testid="computer-edit-template">
              <PencilRulerIcon aria-hidden />
              {EDIT_TEMPLATE}
            </Button>
          )}
        </>
      }
      data-testid="computer-draft-notice"
    >
      {editingText(template?.name ?? computer.name)}
    </Notice>
  )
}

/** Where a preview comes from and when it ends, with Discard after asking, which discards the preview as it was when
 * asked. */
function PreviewNotice({ node, computer, deadline }: { node: NodeId; computer: Computer; deadline: number }) {
  const template = useTemplateOf(node, computer)
  const remove = useApp((state) => state.removeComputer)
  const soon = useClock((now) => endsSoon(deadline, now))
  const [busy, setBusy] = useState(false)
  const [reviewed, setReviewed] = useState<Computer | null>(null)
  const discard = async (preview: Computer) => {
    setBusy(true)
    const refused = await remove(node, preview, true)
    setBusy(false)
    if (refused) toast.error(sentence(refused.error))
  }
  return (
    <Notice
      tone={soon ? "warning" : "info"}
      action={
        <>
          <PreviewLeft deadline={deadline} />
          <ConfirmAction title={discardTitle(computer.name)} detail={DISCARD_DETAIL} confirm={DISCARD} open={reviewed !== null} onOpenChange={(open) => setReviewed(open ? computer : null)} onConfirm={() => { if (reviewed) void discard(reviewed) }} testId="desktop-discard-confirm">
            <Button size="xs" variant="outline" disabled={busy} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="desktop-discard">
              <Trash2Icon aria-hidden />
              {DISCARD_PREVIEW}
            </Button>
          </ConfirmAction>
        </>
      }
      data-testid="computer-preview-notice"
    >
      {`${sourceText(computer, template) ?? computer.name}. ${endsAt(deadline)}.`}
    </Notice>
  )
}

/** The line a desktop shows under its header for a computer from a template: what a draft edits, or when a preview
 * ends. Nothing for any other computer, a disposable one included. */
export function DesktopLifecycle({ node, computer }: { node: NodeId; computer: Computer }) {
  const kind = kindOf(computer)
  useWatchTemplates(node, kind !== "independent")
  const template = useTemplateOf(node, computer)
  const deadline = computer.lifecycle?.deadline_ms ?? null
  if (kind === "draft") return <div className="desktop-lifecycle"><DraftNotice node={node} computer={computer} /></div>
  if (isPreview(computer, template) && deadline !== null) return <div className="desktop-lifecycle"><PreviewNotice node={node} computer={computer} deadline={deadline} /></div>
  return null
}
