import { z } from "zod"

export const FRAME_MIN_HEIGHT = 200
export const FRAME_MAX_HEIGHT = 1200
export const FRAME_DEFAULT_HEIGHT = 360
/** The corner of a frame's box whose drag resizes it, after which its page no longer sets its height. */
export const RESIZE_CORNER = 24
export const THEME_COLORS = [
  "background",
  "foreground",
  "muted",
  "muted-foreground",
  "primary",
  "primary-foreground",
  "border",
  "accent",
  "accent-foreground"
] as const
const color = z
  .string()
  .min(1)
  .max(128)
  .regex(/^[\w\s#.,%()+/-]+$/)
export const frameThemeSchema = z.strictObject({
  type: z.literal("caudra:theme"),
  version: z.literal(1),
  theme: z.enum(["light", "dark"]),
  colors: z.strictObject({
    background: color,
    foreground: color,
    muted: color,
    "muted-foreground": color,
    primary: color,
    "primary-foreground": color,
    border: color,
    accent: color,
    "accent-foreground": color
  })
})
const heightSchema = z.strictObject({
  type: z.literal("caudra:height"),
  version: z.literal(1),
  height: z.number().finite().positive()
})

export function frameHeight(
  event: Pick<MessageEvent, "data" | "source" | "origin">,
  source: Window | null
): number | null {
  if (!source || event.source !== source || event.origin !== "null") return null
  const parsed = heightSchema.safeParse(event.data)
  return parsed.success
    ? Math.min(FRAME_MAX_HEIGHT, Math.max(FRAME_MIN_HEIGHT, Math.ceil(parsed.data.height)))
    : null
}

export function frameTheme() {
  const root = document.documentElement
  const style = getComputedStyle(root)
  return frameThemeSchema.parse({
    type: "caudra:theme",
    version: 1,
    theme: root.classList.contains("dark") ? "dark" : "light",
    colors: Object.fromEntries(
      THEME_COLORS.map((key) => [key, style.getPropertyValue(`--${key}`).trim()])
    )
  })
}
