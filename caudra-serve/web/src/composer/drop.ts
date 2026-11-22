import { imageRefusal, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, MAX_PDF_BYTES, type Draft } from "@/composer/draft"
import type { UploadFile } from "#web/workbench/uploads/items"

/** The folder, under the session's directory, that files dropped on the chat upload to. */
export const CHAT_UPLOADS = ".caudra/uploads"
/** What the upload folder's own ignore file holds: everything in the folder, itself included. */
export const IGNORE_EVERYTHING = "*\n"

/** Which of the `files` dropped on a chat attach to `draft` as they are: the images, and the PDFs
 * when the server reads them, each at the top of the drop, while the draft has room for them.
 * The rest upload to the worktree. */
export function splitDrop(files: readonly UploadFile[], draft: Draft, pdf: boolean): { attached: File[]; uploaded: UploadFile[] } {
  let count = draft.attachments.filter(attachment => attachment.kind !== "context").length
  let bytes = draft.attachments.reduce((size, attachment) => size + attachment.size, 0)
  const attached: File[] = []
  const uploaded: UploadFile[] = []
  for (const dropped of files) {
    const { path, file } = dropped
    const fits = count < MAX_ATTACHMENTS && bytes + file.size <= MAX_ATTACHMENT_BYTES
    if (fits && !path.includes("/") && attaches(file, pdf)) {
      attached.push(file)
      count++
      bytes += file.size
    } else uploaded.push(dropped)
  }
  return { attached, uploaded }
}

const attaches = (file: File, pdf: boolean) => imageRefusal(file) === null || (pdf && file.type === "application/pdf" && file.size <= MAX_PDF_BYTES)
