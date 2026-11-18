import { expect, test } from "bun:test"

import { contextAttachment, draftFromBlocks, fileMention, readAttachment, textAttachment } from "@/composer/draft"
import { UUID_V4, insecureOrigin } from "@/test/insecure"

test("every attachment gets an id on a page served over plain HTTP", async () => {
  const attachments = await insecureOrigin(async () => [
    contextAttachment({ label: "Reply", text: "Quoted reply text." }),
    textAttachment("Keep this text intact."),
    fileMention("/project", "src/main.rs")!,
    await readAttachment(new File(["abc"], "shot.png", { type: "image/png" }), false),
    await readAttachment(new File(["pdf"], "spec.pdf", { type: "application/pdf" }), true),
    ...draftFromBlocks([{ type: "image", data: "YWJj", mimeType: "image/png" }]).attachments
  ])
  expect(attachments.map((attachment) => UUID_V4.test(attachment.id))).toEqual(attachments.map(() => true))
})
