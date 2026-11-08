import { useEffect, useState } from "react"

import { MCP_RESOURCES_FEATURE, type McpRead, type McpResource, type McpResources } from "@/acp/mcp"
import { IMAGE_TYPES, MAX_IMAGE_BYTES, type Attachment, type Context } from "@/composer/draft"
import { MAX_SUGGESTIONS, type Suggestion } from "@/composer/suggestions"
import { randomId } from "@/lib/random-id"
import { sessionFeatures, useApp } from "@/store"

const MCP_SUGGESTION = "mcp:"
const TARGET_SEPARATOR = "\n"
export const TRUNCATED_MARK = " (truncated)"
export const MCP_CONNECTING = "MCP servers are still starting, so more resources may appear."

export interface McpTarget {
  server: string
  uri: string
}

/** What a read of `resource` from `server` adds to the draft: a chip per text,
 * an image for each image within the composer's limits, and a chip naming each
 * other blob, which is left out. */
export function resourceAttachments(
  server: string,
  resource: Pick<McpResource, "uri" | "name" | "title">,
  read: McpRead
): { contexts: Context[]; images: Attachment[] } {
  const contexts: Context[] = []
  const images: Attachment[] = []
  for (const content of read.contents) {
    const name =
      content.uri === resource.uri
        ? (resource.title ?? resource.name)
        : content.uri.split("/").at(-1) || content.uri
    const label = `${server}: ${name}${read.truncated ? TRUNCATED_MARK : ""}`
    const source = { kind: "resource" as const, uri: content.uri }
    if (content.type === "text") {
      contexts.push({ label, text: content.text, source })
      continue
    }
    const size = content.data === undefined ? 0 : Math.floor((content.data.length * 3) / 4)
    if (
      content.data !== undefined &&
      IMAGE_TYPES.includes(content.mimeType ?? "") &&
      size <= MAX_IMAGE_BYTES
    )
      images.push({
        id: randomId(),
        kind: "image",
        name: label,
        size,
        mimeType: content.mimeType!,
        data: content.data
      })
    else
      contexts.push({
        label,
        text: `${content.uri} (${content.mimeType ?? "binary data"}) was not attached, because the web client attaches only text and images.`,
        source
      })
  }
  return { contexts, images }
}

export function mcpTarget(suggestion: Pick<Suggestion, "id">): McpTarget | null {
  if (!suggestion.id.startsWith(MCP_SUGGESTION)) return null
  const [server, uri] = suggestion.id.slice(MCP_SUGGESTION.length).split(TARGET_SEPARATOR)
  return uri === undefined ? null : { server, uri }
}

export function findResource(
  listing: McpResources | null,
  { server, uri }: McpTarget
): McpResource | undefined {
  return listing?.servers
    .find((entry) => entry.server === server)
    ?.resources.find((entry) => entry.uri === uri)
}

/** The resources an `@` mention can name, grouped by server, as `@server:uri`. */
export function resourceSuggestions(listing: McpResources | null, query: string): Suggestion[] {
  const search = query.toLowerCase()
  const colon = search.indexOf(":")
  return (listing?.servers ?? [])
    .flatMap(({ server, resources }) => {
      const term =
        colon > 0 && search.slice(0, colon) === server.toLowerCase()
          ? search.slice(colon + 1)
          : search
      return resources
        .filter((resource) =>
          [`${server}:${resource.uri}`, resource.name, resource.title ?? ""].some((text) =>
            text.toLowerCase().includes(term)
          )
        )
        .map((resource) => ({
          id: `${MCP_SUGGESTION}${server}${TARGET_SEPARATOR}${resource.uri}`,
          label: resource.title ?? resource.name,
          detail: resource.uri,
          insert: `@${server}:${resource.uri}`,
          group: server
        }))
    })
    .slice(0, MAX_SUGGESTIONS)
}

/** The session's MCP resources, asked for once `wanted`, and again each time
 * it turns on while a server is still starting. */
export function useMcpResources(sessionId: string, wanted: boolean): McpResources | null {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(MCP_RESOURCES_FEATURE))
  const mcpResources = useApp((state) => state.mcpResources)
  const [listing, setListing] = useState<McpResources | null>(null)
  const stale = listing === null || listing.connecting
  useEffect(() => {
    if (!supported || !wanted || !stale) return
    let current = true
    mcpResources(sessionId).then(
      (loaded) => current && setListing(loaded),
      () => undefined
    )
    return () => {
      current = false
    }
  }, [supported, wanted, stale, sessionId, mcpResources])
  return supported ? listing : null
}
