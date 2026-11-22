import type { ContentBlock } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import type { TokenEstimate } from "@/acp/tokens"
import { contextAttachment, fileMention, withText, type Attachment } from "@/composer/draft"
import { attachmentTokens, type Estimator } from "@/composer/estimate"

const SESSION = "estimate-session"
const TOKENS = 1_234
const REFUSED = "the session closed"

function quote(text: string): Attachment {
  return contextAttachment({ label: "Reply", text, source: { kind: "selection" } })
}

/** An estimator that answers `answer` and keeps what it was asked. */
function estimator(answer: (items: ContentBlock[][]) => TokenEstimate | null | Error) {
  const asked: ContentBlock[][][] = []
  const estimate: Estimator = async (_sessionId, items) => {
    asked.push(items)
    const answered = answer(items)
    if (answered instanceof Error) throw answered
    return answered
  }
  return { asked, estimate }
}

const counted = (items: ContentBlock[][]): TokenEstimate => ({ tokens: items.map(() => TOKENS), total: TOKENS * items.length })

test("the same content is asked about once, and an edit asks again", async () => {
  const { asked, estimate } = estimator(counted)
  const attachment = quote("asked once")

  expect(await attachmentTokens(estimate, SESSION, attachment)).toBe(TOKENS)
  expect(await attachmentTokens(estimate, SESSION, { ...attachment })).toBe(TOKENS)
  await attachmentTokens(estimate, SESSION, withText(attachment, "edited"))

  expect(asked).toHaveLength(2)
  expect(asked[0]).toEqual([[{ type: "resource", resource: { uri: "context:Reply", mimeType: "text/plain", text: "asked once" } }]])
})

test("a file link has no count, and is not asked about twice", async () => {
  const { asked, estimate } = estimator((items) => ({ tokens: items.map(() => null), total: 0 }))
  const link = fileMention("/project", "src/estimated.rs")!

  expect(await attachmentTokens(estimate, SESSION, link)).toBeNull()
  expect(await attachmentTokens(estimate, SESSION, link)).toBeNull()
  expect(asked).toHaveLength(1)
})

test.each<[string, TokenEstimate | null | Error]>([
  ["a server that cannot say", null],
  ["a refused request", new Error(REFUSED)]
])("%s is asked again next time", async (named, first) => {
  let answers = 0
  const { asked, estimate } = estimator((items) => (answers++ === 0 ? first : counted(items)))
  const attachment = quote(`asked again after ${named}`)

  await attachmentTokens(estimate, SESSION, attachment).catch(() => null)

  expect(await attachmentTokens(estimate, SESSION, attachment)).toBe(TOKENS)
  expect(asked).toHaveLength(2)
})
