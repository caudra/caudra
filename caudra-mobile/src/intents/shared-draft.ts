import { ATTACHMENTS_TOO_LARGE, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, type Attachment, type Draft } from "@/composer/draft"
import { errorMessage } from "@/lib/error-message"
import type { Source } from "@/sessions/source"
import type { LocalFile } from "~/composer/pick-attachment"
import type { ShareLimits, ShareRefusal, SharedContent } from "../../modules/intents"

/** Every share is one source, since another app's share names no source of its own: the session the
 * last share went to leads the next. */
export const SHARE_SOURCE: Source = { kind: "other", key: "share" }

/** What a share may bring in: what one message may carry. */
export const SHARE_LIMITS: ShareLimits = { maxFiles: MAX_ATTACHMENTS, maxBytes: MAX_ATTACHMENT_BYTES }
export const UNREADABLE_SHARE = "Caudra could not read a shared file. Try sharing it again."
export const SHARE_REFUSALS: Record<ShareRefusal, string> = { count: ATTACHMENTS_TOO_LARGE, size: ATTACHMENTS_TOO_LARGE, unreadable: UNREADABLE_SHARE }

/** The text a share carries: its subject above its text, unless the text already holds it. */
export function sharedText({ text, subject }: Pick<SharedContent, "text" | "subject">): string {
  if (subject && text && !text.includes(subject)) return `${subject}\n${text}`
  return text ?? subject ?? ""
}

/** A draft of what was shared, reading each file with `read`, and why any file was left out. */
export async function sharedDraft(
  shared: SharedContent,
  read: (file: LocalFile) => Promise<Attachment>
): Promise<{ draft: Draft; problems: string[] }> {
  const problems = new Set<string>(shared.refusal === null ? [] : [SHARE_REFUSALS[shared.refusal]])
  const attachments: Attachment[] = []
  for (const file of shared.files) {
    try {
      attachments.push(await read({ uri: file.uri, name: file.name, type: file.mime }))
    } catch (error) {
      problems.add(`${file.name}: ${errorMessage(error)}`)
    }
  }
  return { draft: { text: sharedText(shared), attachments }, problems: [...problems] }
}
