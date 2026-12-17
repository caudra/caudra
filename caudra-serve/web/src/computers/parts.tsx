import { useState, type ComponentProps, type ReactNode } from "react"
import { cn } from "cn"
import { DownloadIcon, LoaderCircleIcon, MonitorIcon, PlayIcon, SquareIcon, SquareTerminalIcon, Trash2Icon, type LucideIcon } from "lucide-react"
import { toast } from "sonner"

import type { Computer, ComputerRefusal, RuntimeStatus } from "@/computers/api"
import { canStart, COMPUTER_STATE, isRunning, isUp } from "@/computers/text"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { ExternalLink, Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { ResourceActions } from "#web/hub-provider-accounts/providers-page"
import { useOpenComputerDesktop, useOpenComputerTerminal } from "./address"

export const START = "Start"
export const STOP = "Stop"
export const REMOVE = "Remove"
export const STOP_AND_REMOVE = "Stop and remove"
export const OPEN_TERMINAL = "Open terminal"
export const OPEN_DESKTOP = "Open desktop"
export const RUNTIME_TITLE = "Computers need a Linux kernel"
export const RUNTIME_DETAIL = "Caudra downloads the Linux kernel once and checks it against its published digest."
export const DOWNLOAD_KERNEL = "Download kernel"
export const DOWNLOADING_KERNEL = "Downloading the kernel…"
export const KERNEL_FAILED = "The kernel did not download"
export const TRY_AGAIN = "Try again"
export const DOWNLOAD_FROM = "Download from"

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

type Action = "desktop" | "terminal" | "start" | "stop" | "remove"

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
}

/** Whether its desktop shows: it has one, runs, and the desktop neither starts nor failed. */
function desktopOpens(computer: Pick<Computer, "state" | "capabilities" | "desktop">): boolean {
  return computer.capabilities.desktop && isRunning(computer) && computer.desktop?.state !== "starting" && computer.desktop?.state !== "failed"
}

/** Start or stop, a terminal while it runs, and remove after asking, which stops one that is up first. A row shows its
 * desktop too and keeps remove in its menu, and a page header puts remove first and the terminal last. Answers once the
 * computer is gone through `removed`. */
export function ComputerActions({ node, computer, layout, removed }: { node: NodeId; computer: Computer; layout: "row" | "header"; removed?: () => void }) {
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const remove = useApp((state) => state.removeComputer)
  const openTerminal = useOpenComputerTerminal()
  const openDesktop = useOpenComputerDesktop()
  const [busy, setBusy] = useState<Action | null>(null)
  const [asking, setAsking] = useState(false)
  const up = isUp(computer)
  const run = async (action: Action, call: () => Promise<{ error: string } | string | null>) => {
    setBusy(action)
    try {
      said(await call())
    } finally {
      setBusy(null)
    }
  }
  const removing = async () => {
    const refusal = await remove(node, computer.name, up)
    if (refusal === null) removed?.()
    return refusal
  }
  const confirm = (asker?: ReactNode) => (
    <ConfirmAction
      title={removeTitle(computer.name)}
      detail={removeDetail(up)}
      confirm={up ? STOP_AND_REMOVE : REMOVE}
      open={asking}
      onOpenChange={setAsking}
      onConfirm={() => void run("remove", removing)}
      testId="computer-remove-confirm"
    >
      {asker}
    </ConfirmAction>
  )
  const terminal = (variant: ComponentProps<typeof Button>["variant"]) =>
    isRunning(computer) && <ActionButton action="terminal" busy={busy} icon={SquareTerminalIcon} label={OPEN_TERMINAL} variant={variant} onClick={() => void run("terminal", () => openTerminal(node, computer.name))} />
  const power = (
    <>
      {canStart(computer) && <ActionButton action="start" busy={busy} icon={PlayIcon} label={START} variant="outline" onClick={() => void run("start", () => start(node, computer.name))} />}
      {up && <ActionButton action="stop" busy={busy} icon={SquareIcon} label={STOP} variant="outline" onClick={() => void run("stop", () => stop(node, computer.name))} />}
    </>
  )
  if (layout === "header") {
    return (
      <div className="flex flex-wrap items-center justify-end gap-2">
        {confirm(<ActionButton action="remove" busy={busy} icon={Trash2Icon} label={REMOVE} variant="ghost" className="text-destructive" />)}
        {power}
        {terminal("default")}
      </div>
    )
  }
  return (
    <ResourceActions>
      {desktopOpens(computer) && <ActionButton action="desktop" busy={busy} icon={MonitorIcon} label={OPEN_DESKTOP} variant="outline" onClick={() => openDesktop(node, computer.name)} />}
      {terminal("outline")}
      {power}
      <RowMenu label={actionsFor(computer.name)} testId="computer-menu" actions={[
        { label: REMOVE, icon: Trash2Icon, destructive: true, movesFocus: true, disabled: busy !== null, onSelect: () => setAsking(true), testId: "computer-remove" },
      ]} />
      {confirm()}
    </ResourceActions>
  )
}

/** Asks for consent to download the guest kernel while `runtime` says it is missing, and tells how the download goes. */
export function RuntimeCard({ node, runtime }: { node: NodeId; runtime: RuntimeStatus }) {
  const install = useApp((state) => state.installComputerRuntime)
  const [failure, setFailure] = useState<string | null>(null)
  if (runtime.installed) return null
  const { install: progress } = runtime
  const downloading = progress.state === "downloading"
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
      <Button className="self-start pointer-coarse:min-h-11" disabled={downloading} onClick={() => void download()} data-testid="computers-download-kernel">
        <DownloadIcon aria-hidden className={downloading ? "animate-pulse motion-reduce:animate-none" : undefined} />
        {downloading ? DOWNLOADING_KERNEL : progress.state === "failed" ? TRY_AGAIN : DOWNLOAD_KERNEL}
      </Button>
    </section>
  )
}
