import { useMemo } from "react"

import { jsonTree } from "@/chat/json-tree"
import { LINK_STYLE, Markdown } from "#web/chat/markdown"
import { linkable } from "@/chat/markdown-blocks"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Caption, Entries, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"

type Block = OutputOf<"Mcp">["blocks"][number]

export const ARGUMENTS = "Arguments"

function ResourceLink({ uri }: { uri: string }) {
  const href = linkable(uri)
  return (
    <p className="break-all">
      {href ? (
        <a href={href} target="_blank" rel="noopener noreferrer" className={LINK_STYLE}>
          {uri}
        </a>
      ) : (
        uri
      )}
    </p>
  )
}

/** A text block: a tree where it is one JSON object or array, else markdown. */
function AnswerText({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <Markdown text={text} /> : <JsonTree value={value} source={text} />
}

function BlockBody({ block }: { block: Block }) {
  switch (block.kind) {
    case "text":
    case "excerpt":
      return <AnswerText text={block.text} />
    case "structured":
      return <JsonTree value={block.value} />
    case "resource":
    case "resource_link":
      return (
        <>
          <ResourceLink uri={block.uri} />
          {block.kind === "resource" && block.text && <Text text={block.text} />}
        </>
      )
    case "image":
    case "audio":
      return (
        <p>
          {block.kind} · {block.bytes.toLocaleString()} bytes{block.mime_type && ` · ${block.mime_type}`}
        </p>
      )
  }
}

/** What an MCP tool was asked and answered: its arguments, its structured
 * content and any text that is JSON as trees, other text as markdown. */
export function McpBody({ value, input }: BodyProps<OutputOf<"Mcp">>) {
  return (
    <>
      {input != null && (typeof input !== "object" || Object.keys(input).length > 0) && (
        <>
          <Caption>{ARGUMENTS}</Caption>
          <JsonTree value={input} />
        </>
      )}
      {value.title && <h4>{value.title}</h4>}
      <Entries entries={value.blocks}>
        {(block, index) => (
          <div key={index} data-block={block.kind}>
            <BlockBody block={block} />
          </div>
        )}
      </Entries>
      {value.structured !== undefined && <JsonTree value={value.structured} />}
      {value.schema_mismatch && <p>{value.schema_mismatch}</p>}
    </>
  )
}
