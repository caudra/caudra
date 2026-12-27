import { useState, type ComponentProps, type ReactNode } from "react"
import { cn } from "cn"
import { CopyIcon, DownloadIcon, FileDownIcon, LayersIcon, LoaderCircleIcon, LockIcon, MonitorIcon, PencilRulerIcon, PinIcon, PinOffIcon, PlayIcon, RotateCcwIcon, ScalingIcon, ShieldIcon, SquareIcon, SquareTerminalIcon, Trash2Icon, XIcon, type LucideIcon } from "lucide-react"
import { toast } from "sonner"

import { adminEditable, CHANGE_ADMIN } from "@/computers/admin"
import type { Computer, ComputerImage, ComputerRefusal, FailedCreate, RuntimeStatus } from "@/computers/api"
import { CHANGE_SIZE, memoryWarning, nextStartText } from "@/computers/size"
import { CLONE, DISCARD_DISPOSABLE_DETAIL, KEEP_COPY, SAVE_FILES } from "@/computers/launches"
import { ADMIN_TERMINAL, DISCARD, DISCARD_DETAIL, DISCARD_PREVIEW, discardTitle, EDIT_TEMPLATE, followLabel, isPreview, kindOf, OPEN_TEMPLATE, pinLabel, pinText, removeDraftDetail, runningVersion } from "@/computers/templates"
import { canStart, COMPUTER_STATE, imageText, isRunning, isUp, stopTitle } from "@/computers/text"
import { useComputerLogs } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { ExternalLink, Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { TransferProgress } from "#web/components/surfaces/transfer-progress"
import { Button } from "#web/components/ui/button"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { ResourceActions } from "#web/hub-provider-accounts/providers-page"
import { useOpenAdminTerminal, useOpenComputerDesktop, useOpenComputerTerminal, useOpenTemplate } from "./address"
import { KeepDialogs, type KeepDialog } from "./copy-dialog"
import { creationSteps, creationTitle, creationTransfer, STARTING_DESKTOP, transferOf } from "./creation"
import { useStopConfirm, useTemplateOf, useTemplatesReady } from "./lifecycle"

export const START = "Start"
export const STOP = "Stop"
export const REMOVE = "Remove"
export const STOP_AND_REMOVE = "Stop and remove"
export const OPEN_TERMINAL = "Open terminal"
export const OPEN_DESKTOP = "Open desktop"
export const RUNTIME_TITLE = "Computers need a Linux kernel"
export const RUNTIME_DETAIL = "Each host downloads the Linux guest kernel once and checks it against its published digest."
export const DOWNLOAD_KERNEL = "Download kernel"
export const KERNEL_FAILED = "The kernel did not download"
export const TRY_AGAIN = "Try again"
export const DOWNLOAD_FROM = "Download from"
export const CANCEL_CREATE = "Cancel"
export const CREATE_FAILED = "Failed"
export const RETRY_RESUMES = "Try again keeps what was already downloaded."
export const DOWNLOADING_KERNEL_TITLE = "Downloading the Linux kernel"
export const NO_OUTPUT = "No output yet."
export const LOADING_LOGS = "Loading logs…"
export const LOGS_TRUNCATED = "Only the end of the output is shown."
export const LOCKED = "Locked"

/** A server's message, which starts lowercase, as a sentence. */
export function sentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1)
}

export function removeTitle(name: string): string {
  return `Remove ${name}?`
}

export function actionsFor(name: string): string {
  return `Actions for ${name}`
}

export function removeDetail(running: boolean): string {
  return `Caudra ${running ? "stops it, then deletes" : "deletes"} its disk and everything on it. This cannot be undone.`
}

export function ComputerStatePill({ computer, className }: { computer: Pick<Computer, "state">; className?: string }) {
  const { label, tone } = COMPUTER_STATE[computer.state]
  return <StatusPill size="sm" tone={tone} label={label} live={isRunning(computer)} className={className} data-testid="computer-state" data-state={computer.state} />
}

/** The size its next start takes, while it runs with another. */
export function NextStartPill({ computer }: { computer: Pick<Computer, "cpus" | "memory_mib" | "disk_gib" | "next_start"> }) {
  const label = nextStartText(computer)
  return label && <StatusPill size="sm" tone="warn" label={label} data-testid="computer-next-start" />
}

/** Warns when `memoryMib` is less than an image recommends. The computer still gets it. */
export function MemoryNotice({ recommendedMib, memoryMib }: { recommendedMib: number | undefined; memoryMib: number | null | undefined }) {
  const warning = memoryWarning(recommendedMib, memoryMib)
  return warning && <Notice tone="warning" data-testid="computer-memory-warning">{warning}</Notice>
}

/** Why a read failed, with a button that reads again. */
export function FailedRead({ refusal, retry, ...props }: { refusal: ComputerRefusal; retry: () => void } & ComponentProps<"div">) {
  return (
    <Notice tone="danger" role="alert" action={<Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={retry}>{TRY_AGAIN}</Button>} {...props}>
      {refusal.error}
    </Notice>
  )
}

/** Toasts a refusal's words, when there is one. */
function said(refusal: { error: string } | string | null) {
  if (refusal !== null) toast.error(typeof refusal === "string" ? refusal : refusal.error)
}

type Action = "desktop" | "terminal" | "start" | "stop" | "remove" | "cancel" | "retry" | "pin"

/** An action's button, which spins while its action runs and is disabled while any does. */
function ActionButton({ action, busy, icon: Icon, label, className, ...props }: { action: Action; busy: Action | null; icon: LucideIcon; label: string } & ComponentProps<typeof Button>) {
  const running = busy === action
  return (
    <Button size="sm" className={cn("pointer-coarse:min-h-11", className)} disabled={busy !== null} aria-busy={running} data-testid={ACTION_TEST_IDS[action]} {...props}>
      {running ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Icon aria-hidden />}
      {label}
    </Button>
  )
}

const ACTION_TEST_IDS: Record<Action, string> = {
  desktop: "computer-open-desktop",
  terminal: "computer-open-terminal",
  start: "computer-start",
  stop: "computer-stop",
  remove: "computer-remove",
  cancel: "computer-cancel",
  retry: "computer-retry",
  pin: "computer-pin",
}

/** Runs one action at a time, toasting what refused it, and tells which runs. */
function useActions() {
  const [busy, setBusy] = useState<Action | null>(null)
  const run = async (action: Action, call: () => Promise<{ error: string } | string | null>) => {
    setBusy(action)
    try {
      said(await call())
    } finally {
      setBusy(null)
    }
  }
  return { busy, run }
}

/** Whether its desktop shows: it has one, runs, and the desktop neither starts nor failed. */
function desktopOpens(computer: Pick<Computer, "state" | "capabilities" | "desktop">): boolean {
  return computer.capabilities.desktop && isRunning(computer) && computer.desktop?.state !== "starting" && computer.desktop?.state !== "failed"
}

/** Start or stop, a terminal while it runs, and remove after asking, which stops one that is up first. A row shows its
 * desktop too and keeps changing its size and remove in its menu, and a page header puts remove first and the terminal
 * last. A computer from a template says what a stop resets, a preview has no stop and is discarded, a draft leads to its
 * template and admin terminal, and a linked computer pins or follows. While a confirmation is open, it shows and acts on
 * the computer as it was listed when the confirmation opened, so confirming never reaches a later boot or another
 * computer that took the name. Answers once the computer is gone through `removed`. A draft or an independent computer
 * on a node that tells its administrator access offers `changeAdmin` in its menu. While a transfer holds it, `locked`
 * says why, and it offers nothing. Its menu has `inSpaces` too, and only those while another space shares it here. */
export function ComputerActions({ node, computer: listed, layout, removed, changeSize, changeAdmin, inSpaces = [], sharedIn = false, locked }: { node: NodeId; computer: Computer; layout: "row" | "header"; removed?: () => void; changeSize?: () => void; changeAdmin?: () => void; inSpaces?: RowAction[]; sharedIn?: boolean; locked?: string | null }) {
  const [asking, setAsking] = useState<{ confirm: "remove" | "reset"; reviewed: Computer } | null>(null)
  const computer = asking?.reviewed ?? listed
  const ask = (confirm: "remove" | "reset" | null) => setAsking(confirm && { confirm, reviewed: listed })
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const remove = useApp((state) => state.removeComputer)
  const changeTemplates = useApp((state) => state.changeTemplates)
  const openTerminal = useOpenComputerTerminal()
  const openAdminTerminal = useOpenAdminTerminal()
  const openDesktop = useOpenComputerDesktop()
  const openTemplate = useOpenTemplate()
  const cancel = useApp((state) => state.cancelComputerCreate)
  const template = useTemplateOf(node, computer)
  const adminReady = useTemplatesReady(node)
  const stopConfirm = useStopConfirm(node, computer)
  const { busy, run } = useActions()
  const [keeping, setKeeping] = useState<KeepDialog | null>(null)
  const up = isUp(computer)
  const kind = kindOf(computer)
  const { lifecycle } = computer
  if (locked) {
    return (
      <ResourceActions>
        <Tooltip>
          <TooltipTrigger asChild>
            <span tabIndex={0} className="inline-flex rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring" aria-label={`${LOCKED}: ${locked}`} data-testid="computer-locked">
              <Button size="sm" variant="outline" disabled className="pointer-coarse:min-h-11" tabIndex={-1}>
                <LockIcon aria-hidden />
                {LOCKED}
              </Button>
            </span>
          </TooltipTrigger>
          <TooltipContent className="max-w-64">{locked}</TooltipContent>
        </Tooltip>
      </ResourceActions>
    )
  }
  if (computer.state === "creating") {
    return (
      <ResourceActions>
        <ActionButton action="cancel" busy={busy} icon={XIcon} label={CANCEL_CREATE} variant="outline" onClick={() => void run("cancel", () => cancel(node, computer.name))} />
      </ResourceActions>
    )
  }
  const removing = async () => {
    const refusal = await remove(node, computer, up)
    if (refusal === null) removed?.()
    return refusal
  }
  const disposable = kind === "disposable"
  const preview = isPreview(computer, template)
  const keeps = disposable && !preview && up
  const clones = lifecycle !== null && lifecycle !== undefined && !disposable && kind !== "draft"
  const removeLabel = disposable ? DISCARD_PREVIEW : REMOVE
  const confirm = (asker?: ReactNode) => (
    <ConfirmAction
      title={disposable ? discardTitle(computer.name) : removeTitle(computer.name)}
      detail={preview ? DISCARD_DETAIL : disposable ? DISCARD_DISPOSABLE_DETAIL : kind === "draft" ? removeDraftDetail(template?.name ?? computer.name) : removeDetail(up)}
      confirm={disposable ? DISCARD : up ? STOP_AND_REMOVE : REMOVE}
      open={asking?.confirm === "remove"}
      onOpenChange={(open) => ask(open ? "remove" : null)}
      onConfirm={() => void run("remove", removing)}
      testId="computer-remove-confirm"
    >
      {asker}
    </ConfirmAction>
  )
  const reset = kind === "linked" && stopConfirm && (
    <ConfirmAction
      title={stopTitle(computer.name)}
      detail={stopConfirm.detail}
      confirm={stopConfirm.confirm}
      open={asking?.confirm === "reset"}
      onOpenChange={(open) => ask(open ? "reset" : null)}
      onConfirm={() => void run("stop", () => stop(node, computer))}
      testId="computer-reset-confirm"
    />
  )
  const stopping = () => (kind === "linked" ? ask("reset") : void run("stop", () => stop(node, computer)))
  const pin = async (version: number | null) => {
    if (!lifecycle || !template) return null
    const answer = await changeTemplates(node, { action: "pin", id: computer.id, revision: lifecycle.revision, version })
    if (isComputerRefusal(answer)) return answer
    toast.success(pinText(computer.name, version, template.name))
    return null
  }
  const pinVersion = lifecycle ? (runningVersion(lifecycle, template) ?? template?.current ?? null) : null
  const terminal = (variant: ComponentProps<typeof Button>["variant"]) =>
    isRunning(computer) && <ActionButton action="terminal" busy={busy} icon={SquareTerminalIcon} label={OPEN_TERMINAL} variant={variant} onClick={() => void run("terminal", () => openTerminal(node, computer.name))} />
  const power = (
    <>
      {canStart(computer) && <ActionButton action="start" busy={busy} icon={PlayIcon} label={START} variant="outline" onClick={() => void run("start", () => start(node, computer))} />}
      {up && !disposable && <ActionButton action="stop" busy={busy} icon={SquareIcon} label={STOP} variant="outline" onClick={stopping} />}
    </>
  )
  const keepActions = [
    ...(keeps ? [{ label: SAVE_FILES, icon: FileDownIcon, movesFocus: true, onSelect: () => setKeeping("save"), testId: "computer-save-files" }] : []),
    ...(keeps ? [{ label: KEEP_COPY, icon: CopyIcon, movesFocus: true, onSelect: () => setKeeping("keep"), testId: "computer-keep" }] : []),
    ...(clones ? [{ label: CLONE, icon: CopyIcon, movesFocus: true, onSelect: () => setKeeping("clone"), testId: "computer-clone" }] : []),
  ]
  const keepDialogs = <KeepDialogs node={node} computer={computer} open={keeping} close={() => setKeeping(null)} />
  if (layout === "header") {
    return (
      <div className="flex flex-wrap items-center justify-end gap-2">
        {confirm(<ActionButton action="remove" busy={busy} icon={Trash2Icon} label={removeLabel} variant="ghost" className="text-destructive" />)}
        {keepActions.map(({ label, icon: Icon, onSelect, testId }) => (
          <Button key={label} size="sm" variant="outline" disabled={busy !== null} className="pointer-coarse:min-h-11" onClick={onSelect} data-testid={testId}>
            <Icon aria-hidden />
            {label}
          </Button>
        ))}
        {power}
        {terminal("default")}
        {reset}
        {keepDialogs}
      </div>
    )
  }
  return (
    <ResourceActions>
      {desktopOpens(computer) && <ActionButton action="desktop" busy={busy} icon={MonitorIcon} label={OPEN_DESKTOP} variant="outline" onClick={() => openDesktop(node, computer.name)} />}
      {terminal("outline")}
      {power}
      {(!sharedIn || inSpaces.length > 0) && <RowMenu label={actionsFor(computer.name)} testId="computer-menu" actions={sharedIn ? inSpaces : [
        ...(template ? [{ label: kind === "draft" ? EDIT_TEMPLATE : OPEN_TEMPLATE, icon: kind === "draft" ? PencilRulerIcon : LayersIcon, onSelect: () => openTemplate(node, template.id), testId: "computer-open-template" }] : []),
        ...(kind === "draft" && adminReady && isRunning(computer)
          ? [{ label: ADMIN_TERMINAL, icon: ShieldIcon, disabled: busy !== null, onSelect: () => void run("terminal", () => openAdminTerminal(node, computer.name)), testId: "computer-admin-terminal" }]
          : []),
        ...(lifecycle?.kind === "linked" && template && lifecycle.pinned !== null
          ? [{ label: followLabel(template.name), icon: PinOffIcon, disabled: busy !== null, onSelect: () => void run("pin", () => pin(null)), testId: "computer-follow" }]
          : []),
        ...(lifecycle?.kind === "linked" && template && lifecycle.pinned === null && pinVersion !== null
          ? [{ label: pinLabel(pinVersion), icon: PinIcon, disabled: busy !== null, onSelect: () => void run("pin", () => pin(pinVersion)), testId: "computer-pin" }]
          : []),
        ...keepActions,
        ...(changeSize ? [{ label: CHANGE_SIZE, icon: ScalingIcon, movesFocus: true, onSelect: changeSize, testId: "computer-change-size" }] : []),
        ...(changeAdmin && adminEditable(computer) ? [{ label: CHANGE_ADMIN, icon: ShieldIcon, movesFocus: true, onSelect: changeAdmin, testId: "computer-change-admin" }] : []),
        ...inSpaces,
        { label: removeLabel, icon: Trash2Icon, destructive: true, movesFocus: true, disabled: busy !== null, onSelect: () => ask("remove"), testId: "computer-remove" },
      ]} />}
      {confirm()}
      {reset}
      {keepDialogs}
    </ResourceActions>
  )
}

/** The end of the output the computer's commands wrote, read again on request. */
export function ComputerLogs({ node, name }: { node: NodeId; name: string }) {
  const { view, reload } = useComputerLogs(node, name)
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        {view.state === "ready" && view.logs.truncated && <span className="text-xs text-muted-foreground">{LOGS_TRUNCATED}</span>}
        <span className="ml-auto">
          <RefreshButton refresh={reload} busy={view.state === "loading"} testId="computer-logs-refresh" />
        </span>
      </div>
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_LOGS}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {view.state === "ready" && (
        view.logs.output === "" ? (
          <EmptyState compact>{NO_OUTPUT}</EmptyState>
        ) : (
          <pre className="max-h-[60vh] overflow-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs whitespace-pre-wrap break-all" data-testid="computer-logs">{view.logs.output}</pre>
        )
      )}
    </div>
  )
}

/** Asks for consent to download the guest kernel while `runtime` says it is missing, and tells how the download goes. */
export function RuntimeCard({ node, runtime }: { node: NodeId; runtime: RuntimeStatus }) {
  const install = useApp((state) => state.installComputerRuntime)
  const [failure, setFailure] = useState<string | null>(null)
  if (runtime.installed) return null
  const { install: progress } = runtime
  const download = async () => {
    setFailure(null)
    setFailure((await install(node))?.error ?? null)
  }
  return (
    <section aria-labelledby="computers-runtime-title" className="flex flex-col gap-2 rounded-xl border bg-card p-4 text-sm" data-testid="computers-runtime">
      <h2 id="computers-runtime-title" className="font-medium">{RUNTIME_TITLE}</h2>
      <p className="text-muted-foreground">{RUNTIME_DETAIL}</p>
      {runtime.download && (
        <p className="text-xs break-all text-muted-foreground">
          {DOWNLOAD_FROM} <ExternalLink href={runtime.download}>{runtime.download}</ExternalLink>
        </p>
      )}
      {progress.state === "failed" && <Notice tone="danger" role="alert">{`${KERNEL_FAILED}: ${progress.error}`}</Notice>}
      {failure && <Notice tone="danger" role="alert">{failure}</Notice>}
      {progress.state === "downloading" ? (
        <TransferProgress title={DOWNLOADING_KERNEL_TITLE} transfer={transferOf(progress.progress)} className="mt-1" data-testid="computers-kernel-progress" />
      ) : (
        <Button className="self-start pointer-coarse:min-h-11" onClick={() => void download()} data-testid="computers-download-kernel">
          <DownloadIcon aria-hidden />
          {progress.state === "failed" ? TRY_AGAIN : DOWNLOAD_KERNEL}
        </Button>
      )}
    </section>
  )
}

/** How the create of `computer` goes, or how its desktop starts once it runs, and nothing otherwise. */
export function CreationProgress({ computer, image, className }: { computer: Computer; image: string; className?: string }) {
  if (computer.progress) {
    const { progress } = computer
    return <TransferProgress title={creationTitle(progress, image)} transfer={creationTransfer(progress)} steps={creationSteps(progress)} className={className} data-testid="computer-progress" />
  }
  if (isRunning(computer) && computer.desktop?.state === "starting") {
    return <TransferProgress title={STARTING_DESKTOP} transfer={null} className={className} data-testid="computer-progress" />
  }
  return null
}

/** A create that failed once its computer was listed: why, and Try again with the same settings or Remove, which
 * dismisses only this failure. A node too old to name its failures offers no Remove. */
export function FailedCreateCard({ node, failed, images }: { node: NodeId; failed: FailedCreate; images: ComputerImage[] | null }) {
  const retry = useApp((state) => state.retryComputer)
  const dismiss = useApp((state) => state.dismissFailedCreate)
  const { busy, run } = useActions()
  const { id } = failed
  return (
    <ListCard
      icon={MonitorIcon}
      title={failed.name}
      pills={
        <>
          <StatusPill size="sm" tone="error" label={CREATE_FAILED} data-testid="computer-state" data-state="failed" />
          <ResourceActions>
            {id !== undefined && <ActionButton action="remove" busy={busy} icon={Trash2Icon} label={REMOVE} variant="ghost" onClick={() => void run("remove", () => dismiss(node, id))} />}
            <ActionButton action="retry" busy={busy} icon={RotateCcwIcon} label={TRY_AGAIN} variant="outline" onClick={() => void run("retry", () => retry(node, failed.name))} />
          </ResourceActions>
        </>
      }
      meta={<span className="break-all">{failed.archive ?? imageText({ image: failed.image, image_id: null }, images)}</span>}
      data-testid="computer-row"
      data-computer={failed.name}
      data-failed
    >
      <Notice tone="danger" role="alert" className="mt-2 break-words" data-testid="computer-create-failed">
        <ServerText message={sentence(failed.error)} />
      </Notice>
      {failed.downloaded && <p className="mt-1.5 text-xs text-muted-foreground" data-testid="computer-create-resumes">{RETRY_RESUMES}</p>}
    </ListCard>
  )
}
