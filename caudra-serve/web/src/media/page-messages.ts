import { z } from "zod"

import { FRAME_MAX_HEIGHT, FRAME_MIN_HEIGHT } from "./frame-messages"

/** The opaque origin a sandboxed page posts from. */
const OPAQUE_ORIGIN = "null"
const PAGE_MESSAGE = "caudra:page"
const PAGE_VERSION = 1
/** The most blocked hosts a page reports. */
export const MAX_BLOCKED_HOSTS = 20
const MAX_HOST_CHARS = 253
const MAX_PATH_CHARS = 4096
const MAX_COUNT = 1_000_000
/** The furthest a page reports itself scrolled, in CSS pixels. */
const MAX_OFFSET = 10_000_000

const clamp = (low: number, high: number) => (value: number) => Math.min(high, Math.max(low, value))
const finite = z.number().finite()
const count = finite.transform((value) => clamp(0, MAX_COUNT)(Math.floor(value)))
const offset = finite.transform(clamp(0, MAX_OFFSET))
const fraction = finite.transform(clamp(0, 1))
/** A worktree-relative path that stays inside the worktree. */
const relativePath = z
  .string()
  .min(1)
  .max(MAX_PATH_CHARS)
  .refine((path) => !path.includes("\\") && path.split("/").every((part) => part !== "" && !part.startsWith(".")))
const envelope = { type: z.literal(PAGE_MESSAGE), version: z.literal(PAGE_VERSION) }

const frameMessageSchema = z.discriminatedUnion("kind", [
  z.object({ ...envelope, kind: z.literal("ready"), path: z.string().max(MAX_PATH_CHARS) }),
  z.object({ ...envelope, kind: z.literal("height"), height: finite.transform((value) => clamp(FRAME_MIN_HEIGHT, FRAME_MAX_HEIGHT)(Math.ceil(value))) }),
  z.object({ ...envelope, kind: z.literal("scroll"), fraction, x: offset, y: offset }),
  z.object({
    ...envelope,
    kind: z.literal("blocked"),
    remote: count,
    hosts: z.array(z.string().min(1).max(MAX_HOST_CHARS)).transform((hosts) => [...new Set(hosts)].slice(0, MAX_BLOCKED_HOSTS)),
    fetch: count
  }),
  z.object({ ...envelope, kind: z.literal("open"), path: relativePath, fragment: z.string().max(MAX_PATH_CHARS).nullable() }),
  z.object({ ...envelope, kind: z.literal("external"), url: z.url({ protocol: /^https?$/, normalize: true }) })
])

export type FrameMessage = z.infer<typeof frameMessageSchema>
export type ParentMessage =
  | { type: typeof PAGE_MESSAGE; version: typeof PAGE_VERSION; kind: "embed"; files: boolean }
  | { type: typeof PAGE_MESSAGE; version: typeof PAGE_VERSION; kind: "scroll-to"; fraction: number }
  | { type: typeof PAGE_MESSAGE; version: typeof PAGE_VERSION; kind: "restore"; x: number; y: number }

/** What the page in `source` said, when `event` came from it, else null. */
export function pageMessage(event: Pick<MessageEvent, "data" | "source" | "origin">, source: Window | null): FrameMessage | null {
  if (!source || event.source !== source || event.origin !== OPAQUE_ORIGIN) return null
  return frameMessageSchema.safeParse(event.data).data ?? null
}

export function scrollTo(value: number): ParentMessage {
  return { type: PAGE_MESSAGE, version: PAGE_VERSION, kind: "scroll-to", fraction: clamp(0, 1)(value) }
}

export function embed(files: boolean): ParentMessage {
  return { type: PAGE_MESSAGE, version: PAGE_VERSION, kind: "embed", files }
}

export function restoreScroll(x: number, y: number): ParentMessage {
  return { type: PAGE_MESSAGE, version: PAGE_VERSION, kind: "restore", x: clamp(0, MAX_OFFSET)(x), y: clamp(0, MAX_OFFSET)(y) }
}
