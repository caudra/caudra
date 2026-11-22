import type { ContentBlock } from "@agentclientprotocol/sdk"

import type { TokenEstimate } from "@/acp/tokens"
import { promptBlocks, type Attachment } from "@/composer/draft"
import { cyrb53 } from "@/lib/hash"

/** Cleared whole when full: an attachment's count is cheap to ask for again. */
const MAX_CACHED = 256

export type Estimator = (sessionId: string, items: ContentBlock[][]) => Promise<TokenEstimate | null>

const hashes = new WeakMap<Attachment, string>()
const cache = new Map<string, Promise<number | null>>()

/** The blocks `attachment` sends, as its prompt does. */
function blocksOf(attachment: Attachment): ContentBlock[] {
  return promptBlocks({ text: "", attachments: [attachment] })
}

/** The hash of what `attachment` sends, kept per attachment so a render never hashes an image twice. */
function hashOf(attachment: Attachment, blocks: ContentBlock[]): string {
  let hash = hashes.get(attachment)
  if (hash === undefined) {
    hash = cyrb53(JSON.stringify(blocks))
    hashes.set(attachment, hash)
  }
  return hash
}

/** What `attachment` would add to `sessionId`'s context, asked once for the
 * same content: null for a file link, whose file the agent reads itself.
 * A server that cannot say, or a session not ready to, answers null and is
 * asked again next time. */
export function attachmentTokens(estimate: Estimator, sessionId: string, attachment: Attachment): Promise<number | null> {
  const blocks = blocksOf(attachment)
  const key = `${sessionId}:${hashOf(attachment, blocks)}`
  const known = cache.get(key)
  if (known) return known
  const asked = estimate(sessionId, [blocks]).then(
    (answer) => {
      if (answer === null) cache.delete(key)
      return answer?.tokens[0] ?? null
    },
    (error: unknown) => {
      cache.delete(key)
      throw error
    }
  )
  if (cache.size >= MAX_CACHED) cache.clear()
  cache.set(key, asked)
  return asked
}
