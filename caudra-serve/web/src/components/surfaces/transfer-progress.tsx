import { useEffect, useState, type ComponentProps } from "react"
import { cn } from "cn"
import { CheckIcon } from "lucide-react"

import { Progress } from "#web/components/ui/progress"
import { readTransfer, TEXT_EVERY_MS, type Readout, type Transfer } from "./transfer-progress-model"
import "./transfer-progress.css"

export type StepState = "done" | "current" | "next"

/** One step of a longer operation, such as Download, Unpack or Start. */
export interface TransferStep {
  label: string
  state: StepState
}

/** Keeps `transfer`'s readout, read again on each sample and each second, so a stall shows while no sample comes. */
function useReadout(transfer: Transfer | null): Readout | null {
  const [readout, setReadout] = useState<Readout | null>(() => transfer && readTransfer(null, transfer, Date.now()))
  const { key, done, total, bytesPerSecond, secondsLeft } = transfer ?? {}
  useEffect(() => {
    if (key === undefined || done === undefined || total === undefined || bytesPerSecond === undefined || secondsLeft === undefined) {
      setReadout(null)
      return
    }
    const sample = { key, done, total, bytesPerSecond, secondsLeft }
    const read = () => setReadout((previous) => readTransfer(previous, sample, Date.now()))
    read()
    const timer = setInterval(read, TEXT_EVERY_MS)
    return () => clearInterval(timer)
  }, [key, done, total, bytesPerSecond, secondsLeft])
  return transfer && readout?.key === transfer.key ? readout : transfer && readTransfer(null, transfer, Date.now())
}

function Steps({ steps }: { steps: TransferStep[] }) {
  return (
    <ol className="flex flex-none items-center gap-2 text-xs text-muted-foreground" data-testid="transfer-steps">
      {steps.map((step, index) => (
        <li key={step.label} aria-current={step.state === "current" ? "step" : undefined} data-state={step.state} className={cn("flex items-center gap-1", step.state === "current" && "font-medium text-foreground")}>
          {index > 0 && <span aria-hidden className="text-muted-foreground/60">·</span>}
          {step.state === "done" && <CheckIcon aria-hidden className="size-3" />}
          {step.label}
        </li>
      ))}
    </ol>
  )
}

/** A titled progress bar: determinate with a total, indeterminate without, and one line of bytes, pace and time left.
 * Screen readers hear the title as it changes, and read the line as the bar's value. */
export function TransferProgress({ title, transfer, steps, className, ...props }: { title: string; transfer: Transfer | null; steps?: TransferStep[] } & ComponentProps<"div">) {
  const readout = useReadout(transfer)
  const fraction = readout?.fraction ?? null
  const line = readout?.line ?? ""
  return (
    <div className={cn("flex min-w-0 flex-col gap-1.5", className)} data-testid="transfer-progress" {...props}>
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <p aria-live="polite" className="min-w-0 truncate text-sm font-medium" title={title} data-testid="transfer-title">{title}</p>
        {steps && <Steps steps={steps} />}
      </div>
      <Progress
        value={fraction === null ? null : fraction * 100}
        aria-label={title}
        aria-valuetext={line || title}
        indicatorClassName={fraction === null ? "transfer-indeterminate" : "transition-transform duration-300 ease-linear motion-reduce:transition-none"}
        className="h-1.5"
      />
      <p aria-hidden className="min-h-4 text-xs text-muted-foreground tabular-nums" data-testid="transfer-line">{line}</p>
    </div>
  )
}
