const CODE_FENCE = "`"

export interface TextSpan {
  text: string
  code: boolean
}

/**
 * Splits a message the server wrote for terminals, such as a refused sign-in,
 * into plain and `code` spans, trimmed, so the page never shows raw backticks.
 * A message with an unpaired backtick shows as plain text without them.
 */
export function serverTextSpans(message: string): TextSpan[] {
  const parts = message.trim().split(CODE_FENCE)
  if (parts.length % 2 === 0) {
    return [{ text: parts.join(""), code: false }]
  }
  return parts
    .map((text, index) => ({ text, code: index % 2 === 1 }))
    .filter((span) => span.text !== "")
}
