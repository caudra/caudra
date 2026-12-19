import type { Computer, ComputerImage, ComputerState } from "@/computers/api"
import type { PillTone } from "@/lib/state-tone"

const MIB_PER_GIB = 1024
const BITS_PER_BYTE = 8
const BYTES_PER_KIB = 1024
const BITS_PER_MBIT = 1_000_000
/** What a desktop's screen is called to assistive technology. */
export const DESKTOP_LABEL = "Desktop"
/** What `created_by` holds for a computer a person created: `USER_CREATOR` in `caudra-computer/src/registry.rs`. */
const USER_CREATOR = "user"

export const DESKTOP_FREE = "Nobody controls this desktop. Click it to use it."
export const DESKTOP_YOURS = "You control this desktop."
export const DESKTOP_AGENTS = "The agent controls this desktop."
export const DESKTOP_IGNORED = "The agent is driving. Your input wasn't sent."
export const TAKE_OVER = "Take over"
export const HAND_BACK = "Hand back"
export const KEEP_WATCHING = "Keep watching"
export const OWNER_CHIP = { agent: "Agent", user: "You", unclaimed: "Free" } as const
export const CONNECTING = "Connecting…"
export const RECONNECTING = "Reconnecting…"
export const DISCONNECTED = "Disconnected"
export const RETRY = "Retry"
export const FIRST_FRAME = "Waiting for the first frame…"
export const DESKTOP_STARTING_UP = "Starting the desktop…"
export const COMPUTER_STOPPED = "The computer is stopped."
export const SHOW_LOGS = "Show logs"
export const RELEASE_KEYBOARD = "Release"
export const ESC_TWICE = "press Esc twice to release"
export const HOLD_ESC = "hold Esc to exit full screen"
export const KEYS = "Keys"
export const CLIPBOARD = "Clipboard"
export const SEND_CLIPBOARD = "Send my clipboard to the desktop"
export const COPY_CLIPBOARD = "Copy the desktop's clipboard"
export const CLIPBOARD_EMPTY = "The desktop's clipboard is empty."
export const CLIPBOARD_NEEDS_CONTROL = "Take over the desktop to use its clipboard."
export const GRAB = "Grab"
export const GRAB_DESKTOP = "Entire desktop"
export const GRAB_AREA = "Select area"
export const FIT = "Fit"
export const ACTUAL_SIZE = "1:1"
export const FULL_SCREEN = "Full screen"
export const EXIT_FULL_SCREEN = "Exit full screen"
export const MORE = "More"
export const COMPUTER_DETAILS = "Computer details"
export const REFRESH_SCREEN = "Refresh screen"
export const STOP_COMPUTER = "Stop computer…"
export const STOP = "Stop"
export const STOP_DETAIL = "Programs running in it end. Its disk and files stay."
export const OPEN_IN_TAB = "Open in a tab"
export const DISMISS = "Dismiss"
export const STEER_MORE = "Steer…"
export const HAND_BACK_MORE = "Hand back…"
export const LIVE = "Live"
export const CLIPBOARD_UNREADABLE = "Caudra can't read your clipboard. Allow clipboard access for this site, then try again."
export const GRAB_ADDS_TO = "Grab adds to"
export const SELECTING_AREA = "Drag over the desktop to capture an area. Press Escape to cancel."
export const WAITS_FOR_DESKTOP = "Waits for this desktop"
export const DESKTOP_CONTROL = "Desktop control"
export const KEY_ROW = "Keys for the desktop"
export const FUNCTION_KEYS = "F1–F12"
export const IDENTITY = {
  machine: "Machine",
  image: "Image",
  state: "State",
  screen: "Screen",
  connection: "Connection",
  roundTrip: "Round trip",
  picture: "Picture",
  rate: "Data",
  frames: "Frames",
  timing: "Encode, decode",
} as const
export const PICTURE = "Picture"
export const PICTURE_CHOICES = { auto: "Auto", sharp: "Sharp", dataSaver: "Data saver" } as const
export const RESOLUTION = "Resolution"
export const MATCH_WINDOW_LABEL = "Match window"
export const RESIZE_NEEDS_CONTROL = "Take over the desktop to change its size."

export function stopTitle(name: string): string {
  return `Stop ${name}?`
}

export function screenText(width: number, height: number): string {
  return `${width}×${height}`
}

/** The picture last sent: lossless, or its JPEG quality, and its scale. */
export function pictureText(quality: number, scale: number, lossless: boolean): string {
  return `${lossless ? "Lossless" : `Quality ${quality}`}, ${Math.round(scale * 100)}% scale`
}

/** `bytes` a second, in Mbit/s from 1 Mbit/s up and in KiB/s below. */
export function rateText(bytes: number): string {
  const bits = bytes * BITS_PER_BYTE
  return bits >= BITS_PER_MBIT ? `${(bits / BITS_PER_MBIT).toFixed(1)} Mbit/s` : `${Math.round(bytes / BYTES_PER_KIB)} KiB/s`
}

/** Frames a second: those the screen changed in, those sent, those the viewer acknowledged, and those the outgoing
 * budget held back. */
export function framesText(produced: number, sent: number, acked: number, refused: number): string {
  const text = `${produced} fps, ${sent} sent, ${acked} acked a second`
  return refused ? `${text}, ${refused} held back` : text
}

/** How long a frame took to encode and to decode, on average. */
export function timingText(encodeMs: number, decodeMs: number | null): string {
  const decode = decodeMs === null ? "–" : `${decodeMs.toFixed(1)} ms`
  return `${encodeMs.toFixed(1)} ms, ${decode}`
}


export function screenshotName(name: string, area: boolean): string {
  return area ? `Screenshot of ${name}, selected area` : `Screenshot of ${name}`
}

export function desktopOf(name: string): string {
  return `${name} desktop`
}

export function keysGoTo(name: string): string {
  return `Keys go to ${name}`
}

/** The keyboard capture line: who controls the desktop, where keys go, and how to let them go. */
export function capturedText(name: string, locked: boolean): string {
  return `${DESKTOP_YOURS} ${keysGoTo(name)} · ${locked ? HOLD_ESC : ESC_TWICE}`
}

/** Session `title` in quotes, as text names it. */
export function quoted(title: string): string {
  return `“${title}”`
}

/** That `waiter` waits for the user, for `reason` when it gave one. */
export function waitingForYou(waiter: string, reason: string | null): string {
  return reason ? `${waiter} is waiting for you: ${reason}` : `${waiter} is waiting for you.`
}

export function disconnected(reason: string | null): string {
  return reason ? `${DISCONNECTED}. ${reason}` : DISCONNECTED
}

export function desktopFailed(reason: string): string {
  return `The desktop failed: ${reason}`
}

export function machineOffline(machine: string): string {
  return `${machine} is offline.`
}

export function slowText(rttMs: number): string {
  return `Slow · ${Math.round(rttMs)} ms`
}

export function copiedFrom(size: string, truncated: boolean): string {
  return truncated ? `Copied the first ${size} from the desktop` : `Copied ${size} from the desktop`
}

export function sentTo(size: string): string {
  return `Sent ${size} to the desktop's clipboard`
}

export function clipboardTooLarge(size: string, limit: string): string {
  return `Your clipboard holds ${size}. The desktop's clipboard takes at most ${limit}.`
}

export const COMPUTERS_TITLE = "Computers"
export const CREATED_BY_AGENT = "Created by an agent"

export const COMPUTER_STATE: Record<ComputerState, { label: string; tone: PillTone }> = {
  creating: { label: "Creating", tone: "busy" },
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

/** `mib` in GiB when whole, else in MiB. */
export function memoryText(mib: number): string {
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
