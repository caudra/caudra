import { useState } from "react"
import { cn } from "cn"
import { CopyIcon, FileDownIcon, ShieldCheckIcon, TimerIcon, Trash2Icon, type LucideIcon } from "lucide-react"
import { toast } from "sonner"

import type { Computer } from "@/computers/api"
import { CHANGE_FIREWALL } from "@/computers/firewall"
import { clockText, DISCARD_DISPOSABLE_DETAIL, DISPOSABLE_STATUS_DETAIL, ENDS, endsSoonText, FROM, KEEP_COPY, NETWORK, SAVE_FILES, statusLabel } from "@/computers/launches"
import { DISCARD, DISCARD_PREVIEW, discardTitle, DISPOSABLE_PILL, endsSoon, isPreview, leftText, sourceText, templateOf, templatesOf } from "@/computers/templates"
import type { NodeId } from "@/lib/node"
import { nodeComputers, useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { useClock } from "#web/hooks/use-now"
import { KeepDialogs, type KeepDialog } from "./copy-dialog"
import { STILL_MENU } from "./desktop-keys"
import { FirewallSheet, useFirewallOf } from "./firewall-sheet"
import { sentence } from "./parts"

/** The deadline of `computer` when it is a disposable computer that is no preview, else null. */
export function useDisposableDeadline(node: NodeId, computer: Computer | null | undefined): number | null {
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const lifecycle = computer?.lifecycle
  if (!computer || lifecycle?.kind !== "disposable" || lifecycle.deadline_ms === null) return null
  return isPreview(computer, templateOf(computer, templatesOf(catalog))) ? null : lifecycle.deadline_ms
}

function MenuButton({ icon: Icon, label, destructive = false, onClick, testId }: { icon: LucideIcon; label: string; destructive?: boolean; onClick: () => void; testId: string }) {
  return (
    <button type="button" className={cn("flex min-h-8 items-center gap-2 rounded-md px-2 text-left text-sm hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11", destructive && "text-destructive")} onClick={onClick} data-testid={testId}>
      <Icon aria-hidden className="size-4" />
      {label}
    </button>
  )
}

/** Discards `computer` after asking, which stops it and deletes its disks, as it was when asked. */
function useDiscard(node: NodeId, computer: Computer) {
  const remove = useApp((state) => state.removeComputer)
  const [reviewed, setReviewed] = useState<Computer | null>(null)
  const confirm = (
    <ConfirmAction
      title={discardTitle(computer.name)}
      detail={DISCARD_DISPOSABLE_DETAIL}
      confirm={DISCARD}
      open={reviewed !== null}
      onOpenChange={(open) => setReviewed(open ? computer : null)}
      onConfirm={() => { if (reviewed) void remove(node, reviewed, true).then((refused) => refused && toast.error(sentence(refused.error))) }}
      testId="disposable-discard-confirm"
    />
  )
  return { ask: () => setReviewed(computer), confirm }
}

/** The one header control a disposable computer adds to its desktop: how long it has left, which opens when it ends, where
 * it comes from, its firewall, and saving files, keeping a copy or discarding it. Calls `opened` as a sheet or dialog
 * opens from it. */
export function DisposableStatus({ node, computer, deadline, opened }: { node: NodeId; computer: Computer; deadline: number; opened: () => void }) {
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const [open, setOpen] = useState(false)
  const [keeping, setKeeping] = useState<KeepDialog | null>(null)
  const [firewall, setFirewall] = useState(false)
  const { summary } = useFirewallOf(node, computer)
  const { ask, confirm } = useDiscard(node, computer)
  const left = useClock((now) => leftText(deadline, now))
  const soon = useClock((now) => endsSoon(deadline, now))
  const from = sourceText(computer, templateOf(computer, templatesOf(catalog))) ?? computer.image_id ?? computer.image
  const go = (next: () => void) => {
    setOpen(false)
    opened()
    next()
  }
  return (
    <>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger className={cn("browser-button", soon && "text-amber-700 dark:text-amber-400")} aria-label={statusLabel(left)} title={statusLabel(left)} data-testid="desktop-disposable">
          <TimerIcon />
          <span className="browser-label">{`${DISPOSABLE_PILL} ·`}</span>
          <span className="tabular-nums">{left}</span>
        </PopoverTrigger>
        <PopoverContent align="end" className={cn("flex w-72 max-w-[calc(100vw-1rem)] flex-col gap-3", STILL_MENU)} data-testid="desktop-disposable-menu">
          <div className="flex flex-col gap-0.5">
            <span className="text-sm font-medium">{DISPOSABLE_PILL}</span>
            <span className="text-xs text-muted-foreground">{DISPOSABLE_STATUS_DETAIL}</span>
          </div>
          <dl className="desktop-facts">
            <div className="desktop-fact"><dt>{ENDS}</dt><dd>{`${clockText(deadline)}, ${left}`}</dd></div>
            <div className="desktop-fact"><dt>{FROM}</dt><dd className="break-all">{from}</dd></div>
            <div className="desktop-fact"><dt>{NETWORK}</dt><dd data-testid="disposable-firewall">{summary.label}</dd></div>
          </dl>
          <div className="flex flex-col gap-0.5">
            <MenuButton icon={ShieldCheckIcon} label={CHANGE_FIREWALL} onClick={() => go(() => setFirewall(true))} testId="disposable-change-firewall" />
            <MenuButton icon={FileDownIcon} label={SAVE_FILES} onClick={() => go(() => setKeeping("save"))} testId="disposable-save-files" />
            <MenuButton icon={CopyIcon} label={KEEP_COPY} onClick={() => go(() => setKeeping("keep"))} testId="disposable-keep" />
            <MenuButton icon={Trash2Icon} label={DISCARD_PREVIEW} destructive onClick={() => go(ask)} testId="disposable-discard" />
          </div>
        </PopoverContent>
      </Popover>
      {confirm}
      <KeepDialogs node={node} computer={computer} open={keeping} close={() => setKeeping(null)} />
      {firewall && <FirewallSheet node={node} name={computer.name} close={() => setFirewall(false)} />}
    </>
  )
}

/** The warning a desktop shows under its header as its disposable computer nears its end, with the ways to keep anything. */
export function DisposableEnding({ node, computer, deadline }: { node: NodeId; computer: Computer; deadline: number }) {
  const soon = useClock((now) => endsSoon(deadline, now))
  const [keeping, setKeeping] = useState<KeepDialog | null>(null)
  if (!soon) return null
  return (
    <div className="desktop-lifecycle">
      <Notice
        tone="warning"
        role="status"
        action={
          <>
            <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setKeeping("save")} data-testid="disposable-ending-save">
              <FileDownIcon aria-hidden />
              {SAVE_FILES}
            </Button>
            <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setKeeping("keep")} data-testid="disposable-ending-keep">
              <CopyIcon aria-hidden />
              {KEEP_COPY}
            </Button>
          </>
        }
        data-testid="disposable-ending"
      >
        {endsSoonText(deadline)}
      </Notice>
      <KeepDialogs node={node} computer={computer} open={keeping} close={() => setKeeping(null)} />
    </div>
  )
}
