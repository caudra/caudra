import type { Computer, ComputerImage, ComputerState } from "@/computers/api"
import type { PillTone } from "@/lib/state-tone"

const MIB_PER_GIB = 1024
/** What a desktop's screen is called to assistive technology. */
export const DESKTOP_LABEL = "Desktop"
/** What `created_by` holds for a computer a person created: `USER_CREATOR` in `caudra-computer/src/registry.rs`. */
const USER_CREATOR = "user"

export const COMPUTERS_TITLE = "Computers"
export const CREATED_BY_AGENT = "Created by an agent"

export const COMPUTER_STATE: Record<ComputerState, { label: string; tone: PillTone }> = {
  starting: { label: "Starting", tone: "busy" },
  running: { label: "Running", tone: "ok" },
  paused: { label: "Paused", tone: "warn" },
  stopped: { label: "Stopped", tone: "muted" },
  crashed: { label: "Crashed", tone: "error" },
  missing: { label: "Missing", tone: "error" },
}

/** Whether a computer runs, so it opens terminals. */
export function isRunning(computer: Pick<Computer, "state">): boolean {
  return computer.state === "running"
}

/** Whether its VM is up, even starting or paused, so it can be stopped and is stopped before it is removed. */
export function isUp(computer: Pick<Computer, "state">): boolean {
  return computer.state === "starting" || computer.state === "running" || computer.state === "paused"
}

/** Whether it can be started: it is stopped, or its VM ended on its own. */
export function canStart(computer: Pick<Computer, "state">): boolean {
  return computer.state === "stopped" || computer.state === "crashed"
}

function memoryText(mib: number): string {
  return mib % MIB_PER_GIB === 0 ? `${mib / MIB_PER_GIB} GiB` : `${mib} MiB`
}

/** Its CPUs and memory, as "2 CPUs · 4 GiB". */
export function resourcesText({ cpus, memory_mib }: Pick<Computer, "cpus" | "memory_mib">): string {
  return `${cpus} ${cpus === 1 ? "CPU" : "CPUs"} · ${memoryText(memory_mib)}`
}

/** What it was created from: the catalog's title for a catalog image, else the reference. */
export function imageText(computer: Pick<Computer, "image" | "image_id">, images: ComputerImage[] | null): string {
  const listed = images?.find((image) => image.id === (computer.image_id ?? computer.image))
  return listed?.title ?? computer.image
}

/** Whether it has a desktop and, while it runs, whether that desktop came up. */
export function desktopText({ capabilities, desktop }: Pick<Computer, "capabilities" | "desktop">): string {
  if (!capabilities.desktop) return "No"
  switch (desktop?.state) {
    case "starting":
      return "Starting"
    case "ready":
      return "Ready"
    case "failed":
      return `Failed because ${desktop.reason}`
    default:
      return "Yes"
  }
}

/** Who created it, `user` for a person at a page, else the session whose agent did. */
export function creatorText(createdBy: string): string {
  return createdBy === USER_CREATOR ? "Created by you" : CREATED_BY_AGENT
}
