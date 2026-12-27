import { z } from "zod"

const spaceSchema = z.object({ id: z.string(), path: z.string() })

const questionSchema = z.object({
  kind: z.literal("confirmProject"),
  folder: z.string(),
  localId: z.string(),
  project: z.object({ id: z.string(), name: z.string() }),
  space: spaceSchema,
  otherwise: spaceSchema,
})

/** The question whether `folder` belongs to `project`, which Caudra matched it with, as a machine asks it before it
 * starts a session there. The machine knows the folder as `localId`, `space` is the home of the project, and the session
 * works in `otherwise` if the folder is another project. */
export type ProjectQuestion = z.infer<typeof questionSchema>

/** The question in the data of a refused start, where the start was refused for it. */
export const projectQuestion = (data: unknown): ProjectQuestion | undefined => questionSchema.safeParse(data).data
