import { z } from "zod"

export const MCP_RESOURCES_FEATURE = "mcp/resources"
export const MCP_RESOURCES = "_caudra/mcp/resources"
export const MCP_RESOURCE_READ = "_caudra/mcp/resource/read"

export const mcpResourceSchema = z.object({
  uri: z.string(),
  name: z.string(),
  title: z.string().optional(),
  description: z.string().optional(),
  mimeType: z.string().optional(),
  size: z.number().optional()
})
export const mcpResourcesSchema = z.object({
  servers: z.array(
    z.object({
      server: z.string(),
      resources: z.array(mcpResourceSchema),
      templates: z.array(z.object({ uriTemplate: z.string(), name: z.string() }).loose()),
      truncated: z.boolean()
    })
  ),
  connecting: z.boolean()
})
export const mcpContentSchema = z.discriminatedUnion("type", [
  z.object({
    type: z.literal("text"),
    uri: z.string(),
    mimeType: z.string().optional(),
    text: z.string()
  }),
  z.object({
    type: z.literal("blob"),
    uri: z.string(),
    mimeType: z.string().optional(),
    data: z.string().optional()
  })
])
export const mcpReadSchema = z.object({
  contents: z.array(mcpContentSchema),
  truncated: z.boolean()
})

export type McpResource = z.infer<typeof mcpResourceSchema>
export type McpResources = z.infer<typeof mcpResourcesSchema>
export type McpRead = z.infer<typeof mcpReadSchema>
