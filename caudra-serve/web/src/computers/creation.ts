import type { TransferProgress } from "@/computers/api"
import type { Transfer } from "#web/components/surfaces/transfer-progress-model"
import type { StepState, TransferStep } from "#web/components/surfaces/transfer-progress"

export const STARTING_COMPUTER = "Starting the computer"
export const STARTING_DESKTOP = "Starting the desktop"
export const UNPACKING = "Unpacking"
const DOWNLOAD_STEPS = ["Download", "Unpack", "Start"] as const
const ARCHIVE_STEPS = ["Load", "Start"] as const

/** What a create does now, for the image titled `image`: "Downloading Ubuntu desktop", "Unpacking (layer 3 of 4)". */
export function creationTitle(progress: TransferProgress, image: string): string {
  switch (progress.phase) {
    case "preparing":
      return progress.archive ? `Reading ${progress.archive}` : `Looking up ${image}`
    case "downloading":
      return `Downloading ${image}`
    case "reading":
      return `Reading ${progress.archive ?? image}`
    case "unpacking": {
      const layers = progress.layers
      return layers && layers.count > 0 ? `${UNPACKING} (layer ${Math.min(layers.done + 1, layers.count)} of ${layers.count})` : UNPACKING
    }
    case "starting":
      return STARTING_COMPUTER
  }
}

/** Which step a phase belongs to: Download, Unpack, Start, or for an archive, Load and Start. */
function stepOf(progress: TransferProgress): number {
  if (progress.phase === "starting") return progress.archive ? 1 : 2
  if (progress.archive) return 0
  return progress.phase === "unpacking" ? 1 : 0
}

/** The steps of a create, marked done, current or next. */
export function creationSteps(progress: TransferProgress): TransferStep[] {
  const current = stepOf(progress)
  const state = (index: number): StepState => (index < current ? "done" : index === current ? "current" : "next")
  return (progress.archive ? ARCHIVE_STEPS : DOWNLOAD_STEPS).map((label, index) => ({ label, state: state(index) }))
}

/** The bytes a create moves now, null while it moves none it can count. */
export function creationTransfer(progress: TransferProgress): Transfer | null {
  if (progress.done_bytes === 0 && progress.total_bytes === null) return null
  return transferOf(progress)
}

/** The bytes `progress` tells, as the progress bar reads them. */
export function transferOf(progress: TransferProgress): Transfer {
  return { key: progress.phase, done: progress.done_bytes, total: progress.total_bytes, bytesPerSecond: progress.bytes_per_second, secondsLeft: progress.seconds_left }
}
