import { z } from "zod"

import type { DocsPlace } from "@/docs/address"
import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const DOCS_PATH = "/api/docs"
/** As many results as the palette shows of each kind. */
export const PALETTE_HITS = 5

const segmentSchema = z.object({ text: z.string(), matched: z.boolean() })
const contentsSchema = z.object({
  version: z.string(),
  groups: z.array(
    z.object({
      label: z.string(),
      pages: z.array(
        z.object({ slug: z.string(), parent: z.string().nullable(), title: z.string(), description: z.string() })
      ),
    })
  ),
})
const headingSchema = z.object({
  level: z.number().int(),
  title: z.string(),
  anchor: z.string(),
  line: z.number().int().nonnegative(),
})
const pageSchema = z.object({
  slug: z.string(),
  title: z.string(),
  description: z.string(),
  group: z.string(),
  markdown: z.string(),
  headings: z.array(headingSchema),
})
const foundSchema = z.object({
  matched: z.number().int(),
  corrections: z.array(z.object({ typed: z.string(), used: z.string() })),
  hits: z.array(
    z.object({
      page: z.string(),
      pageTitle: z.string(),
      anchor: z.string().nullable(),
      title: z.string(),
      snippet: z.array(segmentSchema),
    })
  ),
})

/** Every page of the manual under its navigation group. */
export type DocsContents = z.infer<typeof contentsSchema>
/** A page as Markdown, its links into the docs as caudra.ai URLs, and the
 * line each of its headings starts on. */
export type DocsPage = z.infer<typeof pageSchema>
export type DocsHeading = z.infer<typeof headingSchema>
/** The sections holding every searched word, best first. */
export type DocsFound = z.infer<typeof foundSchema>
export type DocsHit = DocsFound["hits"][number]

export interface DocsApi {
  contents: () => Promise<DocsContents>
  page: (slug: string) => Promise<DocsPage>
  search: (words: string, limit?: number) => Promise<DocsFound>
}

export function hitPlace(hit: DocsHit): DocsPlace {
  return { doc: hit.page, section: hit.anchor }
}

/** `Page › Section`, or the page alone for the text under its title. */
export function hitTitle(hit: DocsHit): string {
  return hit.anchor === null ? hit.pageTitle : `${hit.pageTitle} › ${hit.title}`
}

/** The manual the server's build shipped with, as the signed-in browser. */
export function docsApi(fetch: Fetch, storage: TokenStorage): DocsApi {
  const send = signedIn(fetch, storage)
  const get = async <T>(path: string, schema: z.ZodType<T>) =>
    schema.parse(await (await send(path)).json())
  return {
    contents: () => get(DOCS_PATH, contentsSchema),
    page: (slug) => get(`${DOCS_PATH}/pages/${encodeURIComponent(slug)}`, pageSchema),
    search: (words, limit) => {
      const query = new URLSearchParams({ q: words })
      if (limit !== undefined) query.set("limit", String(limit))
      return get(`${DOCS_PATH}/search?${query}`, foundSchema)
    },
  }
}
