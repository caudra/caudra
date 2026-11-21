import { useMemo } from "react"
import { Linking, Text, View } from "react-native"

import { jsonTree } from "@/chat/json-tree"
import { linkable } from "@/chat/markdown-blocks"
import { ARGUMENTS, hasArguments, mediaBlockLine } from "@/chat/tools/bodies"
import type { OutputOf } from "@/chat/tools/output"
import { errorMessage } from "@/lib/error-message"
import { BODY, Caption, Entries, JsonBlock, TextBlock, type BodyProps } from "~/chat/tools/kit"
import { Markdown } from "~/markdown/markdown"
import { nativeNotifier } from "~/servers/notifier"

type Block = OutputOf<"Mcp">["blocks"][number]


function ResourceLink({ uri }: { uri: string }) {
  const href = linkable(uri)
  if (!href) return <Text selectable className={BODY}>{uri}</Text>
  return (
    <Text accessibilityRole="link" className="text-sm text-primary underline" onPress={() => void Linking.openURL(href).catch((error: unknown) => nativeNotifier.error(errorMessage(error)))}>
      {uri}
    </Text>
  )
}

/** A text block: pretty printed where it is one JSON object or array, else markdown. */
function AnswerText({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <Markdown text={text} /> : <JsonBlock value={value} />
}

function BlockBody({ block }: { block: Block }) {
  switch (block.kind) {
    case "text":
    case "excerpt":
      return <AnswerText text={block.text} />
    case "structured":
      return <JsonBlock value={block.value} />
    case "resource":
    case "resource_link":
      return (
        <>
          <ResourceLink uri={block.uri} />
          {block.kind === "resource" && block.text ? <TextBlock text={block.text} /> : null}
        </>
      )
    case "image":
    case "audio":
      return <Text className={BODY}>{mediaBlockLine(block)}</Text>
  }
}

/** What an MCP tool was asked and answered: its arguments, its structured
 * content and any text that is JSON pretty printed, other text as markdown. */
export function McpBody({ value, input }: BodyProps<OutputOf<"Mcp">>) {
  return (
    <>
      {hasArguments(input) && (
        <>
          <Caption>{ARGUMENTS}</Caption>
          <JsonBlock value={input} />
        </>
      )}
      {value.title ? <Text className="text-sm font-medium text-foreground">{value.title}</Text> : null}
      <Entries entries={value.blocks}>
        {(block, index) => (
          <View key={index} testID={`mcp-${block.kind}`} className="gap-1">
            <BlockBody block={block} />
          </View>
        )}
      </Entries>
      {value.structured !== undefined && <JsonBlock value={value.structured} />}
      {value.schema_mismatch ? <Text className={BODY}>{value.schema_mismatch}</Text> : null}
    </>
  )
}
