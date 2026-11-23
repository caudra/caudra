import { useEffect, useState } from "react"

import { TOKENS_ESTIMATE_FEATURE } from "@/acp/tokens"
import type { Attachment } from "@/composer/draft"
import { attachmentTokens } from "@/composer/estimate"
import { sessionFeatures, useApp } from "@/store"

/** What `attachment` would add to `sessionId`'s context, asked `delayMs`
 * after it last changed; null until the server says, and where it cannot. */
export function useAttachmentTokens(sessionId: string, attachment: Attachment, delayMs = 0): number | null {
  const estimate = useApp((state) => state.estimateTokens)
  const offered = useApp(
    (state) => state.sessions[sessionId]?.readiness === "ready" && sessionFeatures(state, sessionId).includes(TOKENS_ESTIMATE_FEATURE)
  )
  const [tokens, setTokens] = useState<number | null>(null)

  useEffect(() => {
    if (!offered) return setTokens(null)
    let current = true
    const timer = setTimeout(() => {
      void attachmentTokens(estimate, sessionId, attachment)
        .catch(() => null)
        .then((counted) => {
          if (current) setTokens(counted)
        })
    }, delayMs)
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [estimate, offered, sessionId, attachment, delayMs])

  return tokens
}
