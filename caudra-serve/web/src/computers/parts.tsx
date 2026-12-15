import { useState } from "react"
import { DownloadIcon, PlayIcon, SquareIcon, SquareTerminalIcon, Trash2Icon } from "lucide-react"
import { toast } from "sonner"

import type { Computer, RuntimeStatus } from "@/computers/api"
import { canStart, COMPUTER_STATE, isRunning } from "@/computers/text"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ExternalLink, Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useOpenComputerTerminal } from "./address"

export const START = "Start"
export const STOP = "Stop"
export const REMOVE = "Remove"
export const STOP_AND_REMOVE = "Stop and remove"
export const OPEN_TERMINAL = "Open terminal"
export const RUNTIME_TITLE = "Computers need a Linux kernel"
export const RUNTIME_DETAIL = "Each computer is a virtual machine that boots a Linux kernel. Caudra downloads the kernel once and checks it against its published digest."
export const DOWNLOAD_KERNEL = "Download kernel"
export const DOWNLOADING_KERNEL = "Downloading the kernel…"
export const KERNEL_FAILED = "The kernel did not download"
export const TRY_AGAIN = "Try again"
export const DOWNLOAD_FROM = "Download from"

export function removeTitle(name: string): string {
  return `Remove ${name}?`
}

export function removeDetail(running: boolean): string {
  return `Caudra ${running ? "stops it, then deletes" : "deletes"} its disk and everything on it. This cannot be undone.`
}

export function ComputerStatePill({ computer, className }: { computer: Pick<Computer, "state">; className?: string }) {
  const { label, tone } = COMPUTER_STATE[computer.state]
  return <StatusPill size="sm" tone={tone} label={label} live={isRunning(computer)} className={className} data-testid="computer-state" data-state={computer.state} />
}

/** Toasts a refusal's words, when there is one. */
function said(refusal: { error: string } | string | null) {
  if (refusal !== null) toast.error(typeof refusal === "string" ? refusal : refusal.error)
}

/** Start or stop, a terminal while it runs, and remove after asking, which stops a running one first. Answers once
 * the computer is gone through `removed`. */
export function ComputerActions({ node, computer, removed }: { node: NodeId; computer: Computer; removed?: () => void }) {
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const remove = useApp((state) => state.removeComputer)
  const openTerminal = useOpenComputerTerminal()
  const [busy, setBusy] = useState(false)
  const running = isRunning(computer)
  const run = async (call: () => Promise<{ error: string } | string | null>) => {
    setBusy(true)
    try {
      said(await call())
    } finally {
      setBusy(false)
    }
  }
  const removing = async () => {
    const refusal = await remove(node, computer.name, running)
    if (refusal === null) removed?.()
    return refusal
  }
  return (
    <div className="flex flex-wrap items-center gap-2" data-testid="computer-actions">
      {running && (
        <Button size="sm" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => void run(() => openTerminal(node, computer.name))} data-testid="computer-open-terminal">
          <SquareTerminalIcon aria-hidden />
          {OPEN_TERMINAL}
        </Button>
      )}
      {canStart(computer) && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => void run(() => start(node, computer.name))} data-testid="computer-start">
          <PlayIcon aria-hidden />
          {START}
        </Button>
      )}
      {running && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => void run(() => stop(node, computer.name))} data-testid="computer-stop">
          <SquareIcon aria-hidden />
          {STOP}
        </Button>
      )}
      <ConfirmAction title={removeTitle(computer.name)} detail={removeDetail(running)} confirm={running ? STOP_AND_REMOVE : REMOVE} onConfirm={() => void run(removing)} testId="computer-remove-confirm">
        <Button size="sm" variant="ghost" className="text-destructive pointer-coarse:min-h-11" disabled={busy} data-testid="computer-remove">
          <Trash2Icon aria-hidden />
          {REMOVE}
        </Button>
      </ConfirmAction>
    </div>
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
