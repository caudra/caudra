import { formatTokens } from "@/chat/turn/facts"
import { attachmentText, type Attachment, type ContextSource } from "@/composer/draft"

export const EDIT = "Edit"
export const VIEW = "View"
export const SENT_UNDER = "The agent reads it under"
export const LINK_NOTE = "Sends a link to this file. The agent reads the file itself."
export const COPY_PATH = "Copy path"
const INLINE_TEXT = "Sent as part of your message"
const PASTED_TEXT = "Pasted text"
const FILE_MENTION = "File mention"
const EMBEDDED_FILE = "Attached file"
const QUOTE = "Quote"
const SOURCES: Record<ContextSource["kind"], string> = {
  selection: "Quoted from the conversation",
  file: "Selected in",
  browser: "Picked on",
  resource: "MCP resource"
}

/** What opening `attachment` from its chip does, and its name: Edit for text it sends, View otherwise. */
export function inspectLabel(attachment: Attachment): string {
  return `${attachmentText(attachment) === null ? VIEW : EDIT} ${attachment.name}`
}

/** Where `attachment` came from, in one line. */
export function attachmentOrigin(attachment: Attachment): string {
  switch (attachment.kind) {
    case "context": {
      const { source } = attachment
      if (!source) return QUOTE
      return source.uri && source.kind !== "selection" ? `${SOURCES[source.kind]} ${source.uri}` : SOURCES[source.kind]
    }
    case "text":
      return attachment.inline ? INLINE_TEXT : PASTED_TEXT
    case "resource": {
      const { block } = attachment
      if (block.type === "resource_link") return FILE_MENTION
      return (block.type === "resource" && block.resource.mimeType) || EMBEDDED_FILE
    }
    case "image":
      return attachment.mimeType
  }
}

/** An estimate as the agent words it: `~340 tokens`, `~2.1k tokens`, `~1 token`. */
export function tokensLabel(tokens: number): string {
  return `~${formatTokens(tokens)} ${tokens === 1 ? "token" : "tokens"}`
}
