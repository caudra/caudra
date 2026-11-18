import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { mcpReadSchema, mcpResourcesSchema } from "@/acp/mcp"
import { contextAttachment, promptBlocks } from "@/composer/draft"
import {
  findResource,
  mcpTarget,
  resourceAttachments,
  resourceSuggestions,
  TRUNCATED_MARK
} from "#web/mcp/resources"

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../chat/fixtures/acp/${name}`, import.meta.url), "utf8"))
const LISTING = mcpResourcesSchema.parse(fixture("mcp-resources.json"))
const READ = mcpReadSchema.parse(fixture("mcp-resource-read.json"))
const SERVER = "docs"
const RESOURCE = { uri: "docs://guide/intro", name: "intro", title: "Introduction" }

describe("MCP resource to composer", () => {
  test("text becomes a chip the model sees under the resource's uri", () => {
    const { contexts } = resourceAttachments(SERVER, RESOURCE, READ)
    expect(contexts[0]).toEqual({
      label: "docs: Introduction",
      text: "# Intro\n",
      source: { kind: "resource", uri: "docs://guide/intro" }
    })
    expect(promptBlocks({ text: "", attachments: [contextAttachment(contexts[0])] })).toEqual([
      {
        type: "resource",
        resource: { uri: "docs://guide/intro", mimeType: "text/plain", text: "# Intro\n" }
      }
    ])
  })

  test("an image blob becomes an image attachment", () => {
    const { images, contexts } = resourceAttachments(SERVER, RESOURCE, READ)
    expect(contexts).toHaveLength(1)
    expect(images).toEqual([
      expect.objectContaining({
        kind: "image",
        name: "docs: logo.png",
        mimeType: "image/png",
        data: "AAAA",
        size: 3
      })
    ])
  })

  test.each([
    [
      "another type",
      {
        type: "blob" as const,
        uri: "docs://archive.zip",
        mimeType: "application/zip",
        data: "AAAA"
      }
    ],
    [
      "data left out past the read limit",
      { type: "blob" as const, uri: "docs://huge.png", mimeType: "image/png" }
    ]
  ])("a blob of %s becomes a chip that says it was not attached", (_, content) => {
    const { contexts, images } = resourceAttachments(SERVER, RESOURCE, {
      contents: [content],
      truncated: false
    })
    expect(images).toEqual([])
    expect(contexts[0].text).toStartWith(`${content.uri} (${content.mimeType}) was not attached`)
  })

  test("a truncated read says so in the chip", () => {
    const { contexts } = resourceAttachments(SERVER, RESOURCE, { ...READ, truncated: true })
    expect(contexts[0].label).toEndWith(TRUNCATED_MARK)
  })

  test("suggestions group under their server and name `@server:uri`", () => {
    const [suggestion] = resourceSuggestions(LISTING, "docs:guide")
    expect(suggestion).toMatchObject({
      label: "intro-0",
      group: SERVER,
      insert: "@docs:docs://guide/intro/0"
    })
    const target = mcpTarget(suggestion)
    expect(target).toEqual({ server: SERVER, uri: "docs://guide/intro/0" })
    expect(findResource(LISTING, target!)?.name).toBe("intro-0")
    expect(resourceSuggestions(LISTING, "nothing like it")).toEqual([])
  })

  test("a file or session suggestion names no resource", () => {
    expect(mcpTarget({ id: "session:abc" })).toBeNull()
  })
})
