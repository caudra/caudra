import { z } from "zod"

import { nodeIdSchema } from "@/lib/node"
import { chatHref, terminalHref } from "~/navigation/routes"

const lastScreenSchema = z.discriminatedUnion("kind", [
  z.object({ server: z.string(), kind: z.literal("chat"), node: nodeIdSchema, session: z.string() }),
  z.object({ server: z.string(), kind: z.literal("terminal"), node: nodeIdSchema, id: z.number().int() }),
])

/** A chat or terminal of paired server `server`, which a cold start reopens. */
export type LastScreen = z.infer<typeof lastScreenSchema>

/** The screen `text` records, or null when it records none well formed. */
export function parseLastScreen(text: string | null): LastScreen | null {
  if (text === null) return null
  try {
    const parsed = lastScreenSchema.safeParse(JSON.parse(text))
    return parsed.success ? parsed.data : null
  } catch {
    return null
  }
}

export function lastScreenHref(screen: LastScreen) {
  return screen.kind === "chat" ? chatHref(screen.node, screen.session) : terminalHref(screen.node, screen.id)
}
