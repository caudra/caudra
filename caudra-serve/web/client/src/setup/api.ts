import { z } from "zod"

import type { Send } from "@/lib/api"

const schema = z.object({ model: z.object({
  ready: z.boolean(), provider: z.string().nullable(), model: z.string().nullable(), reason: z.string().nullable(),
}) })

export type ModelSetup = z.infer<typeof schema>["model"]

export async function fetchSetup(send: Send): Promise<ModelSetup> {
  const response = await send("/api/setup")
  return schema.parse(await response.json()).model
}
