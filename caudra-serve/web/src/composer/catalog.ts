import { z } from "zod"

export const modelCatalogSchema = z.object({
  defaultModel: z.string(),
  models: z.array(
    z.object({
      id: z.string(),
      name: z.string(),
      provider: z.string(),
      contextWindow: z.number(),
      efforts: z.array(z.string()),
      fast: z.boolean(),
    })
  ),
})
export type ModelCatalog = z.infer<typeof modelCatalogSchema>

export function readCatalog(value: unknown): ModelCatalog | null {
  const parsed = modelCatalogSchema.safeParse(value)
  return parsed.success ? parsed.data : null
}
