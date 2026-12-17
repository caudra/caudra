import { useMemo, useSyncExternalStore, type CSSProperties } from "react"
import { cn } from "cn"

import { SELF_NODE } from "@/lib/node"
import { listedNodes, useApp } from "@/store"

const SHAPES = {
  home: <path d="M8 1.5 14.5 7v7.5h-13V7z" />,
  circle: <circle cx="8" cy="8" r="6.5" />,
  triangle: <path d="M8 1.5 15 14H1z" />,
  diamond: <path d="M8 1 15 8 8 15 1 8z" />,
  star: <path d="M8 1.6 9.7 6.25l4.96.19-3.9 3.06 1.35 4.76L8 11.5l-4.11 2.76 1.35-4.76-3.9-3.06 4.96-.19z" />,
  plus: <path d="M5.5 1.5h5v4h4v5h-4v4h-5v-4h-4v-5h4z" />,
  hexagon: <path d="M8 1 14.1 4.5v7L8 15l-6.1-3.5v-7z" />,
}
export type MachineShape = keyof typeof SHAPES
const REMOTE_SHAPES = ["circle", "triangle", "diamond", "star", "plus", "hexagon"] as const satisfies readonly MachineShape[]
export const MACHINE_SHAPES = ["home", ...REMOTE_SHAPES] as const
export const MACHINE_COLORS = { Copper: 50, Gold: 85, Teal: 190, Sky: 225, Blue: 255, Indigo: 280, Violet: 310, Orchid: 335, Gray: null }
const HUES = Object.values(MACHINE_COLORS).filter(hue => hue !== null)
type Color = keyof typeof MACHINE_COLORS
export type MarkChoice = { shape?: MachineShape; color?: Color }
const MARK_KEY = "caudra-machine-mark:"
const listeners = new Set<() => void>()

function subscribe(notify: () => void) {
  if (!listeners.size) window.addEventListener("storage", changed)
  listeners.add(notify)
  return () => {
    listeners.delete(notify)
    if (!listeners.size) window.removeEventListener("storage", changed)
  }
}

function changed(event?: StorageEvent) {
  if (!event?.key || event.key.startsWith(MARK_KEY)) for (const notify of listeners) notify()
}

function read(key: string) {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

export function saveMark(id: string, choice: MarkChoice) {
  const key = MARK_KEY + id
  if (choice.shape || choice.color) localStorage.setItem(key, `${choice.shape ?? ""}:${choice.color ?? ""}`)
  else localStorage.removeItem(key)
  changed()
}

export function useMachineMark(node: string, local?: boolean) {
  const id = useApp(state => node === SELF_NODE || local || listedNodes(state).some(entry => entry.id === node && entry.kind === "local") ? SELF_NODE : node)
  const snapshot = () => read(MARK_KEY + id)
  const stored = useSyncExternalStore(subscribe, snapshot, snapshot)
  return useMemo(() => {
    const [icon, color] = stored?.split(":") ?? []
    const choice: MarkChoice = {
      shape: MACHINE_SHAPES.find(shape => shape === icon),
      color: color && Object.hasOwn(MACHINE_COLORS, color) ? color as Color : undefined,
    }
    return { id, choice, automatic: machineCue(id, id === SELF_NODE) }
  }, [id, stored])
}
const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193

function fnv1a(text: string): number {
  let hash = FNV_OFFSET
  for (let index = 0; index < text.length; index++) hash = Math.imul(hash ^ text.charCodeAt(index), FNV_PRIME)
  return hash >>> 0
}

export function machineCue(node: string, local: boolean): { shape: MachineShape; hue: number | null } {
  if (local) return { shape: "home", hue: null }
  const hash = fnv1a(node)
  return {
    shape: REMOTE_SHAPES[hash % REMOTE_SHAPES.length] ?? REMOTE_SHAPES[0],
    hue: HUES[Math.floor(hash / REMOTE_SHAPES.length) % HUES.length] ?? MACHINE_COLORS.Blue,
  }
}

export function MachineMark({ node, local, className }: { node: string; local?: boolean; className?: string }) {
  const { automatic, choice, id } = useMachineMark(node, local)
  return <MarkGlyph shape={choice.shape ?? automatic.shape} hue={choice.color ? MACHINE_COLORS[choice.color] : automatic.hue} local={id === SELF_NODE} className={className} />
}

export function MarkGlyph({ shape, hue, local, className }: { shape: MachineShape; hue: number | null; local?: boolean; className?: string }) {
  return (
    <svg
      aria-hidden
      viewBox="0 0 16 16"
      className={cn(
        "size-3.5 shrink-0",
        hue === null ? "fill-muted-foreground" : "fill-[oklch(0.56_0.12_var(--machine-hue))] dark:fill-[oklch(0.75_0.12_var(--machine-hue))]",
        className,
      )}
      style={hue === null ? undefined : ({ "--machine-hue": hue } as CSSProperties)}
      data-testid={local === undefined ? undefined : "machine-mark"}
      data-machine={local === undefined ? undefined : local ? "local" : "remote"}
      data-shape={shape}
    >
      {SHAPES[shape]}
    </svg>
  )
}
