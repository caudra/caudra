import { z } from "zod"

export const modelCatalogSchema = z.object({
  defaultModel: z.string(),
  models: z.array(
    z.object({
      id: z.string(),
      name: z.string(),
      provider: z.string(),
      /** Absent from a node older than display names. */
      providerName: z.string().optional(),
      contextWindow: z.number(),
      efforts: z.array(z.string()),
      /** The effort a session started without naming one opens on. Absent from a node older than it. */
      defaultEffort: z.string().optional(),
      fast: z.boolean(),
      favorite: z.boolean().optional()
    })
  )
})
export type ModelCatalog = z.infer<typeof modelCatalogSchema>

export function modelGroups(catalog: ModelCatalog, query: string) {
  const models = catalog.models.filter((model) =>
    `${model.name} ${model.provider} ${model.providerName ?? ""}`.toLowerCase().includes(query.toLowerCase())
  )
  return [
    { name: "Favorites", models: models.filter((model) => model.favorite) },
    { name: "All models", models: models.filter((model) => !model.favorite) }
  ].filter((group) => group.models.length > 0)
}

export function readCatalog(value: unknown): ModelCatalog | null {
  const parsed = modelCatalogSchema.safeParse(value)
  return parsed.success ? parsed.data : null
}
