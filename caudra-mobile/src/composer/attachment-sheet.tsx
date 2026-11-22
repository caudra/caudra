import type { LucideIcon } from "lucide-react-native"
import { useMemo, useState } from "react"
import { Text, TextInput } from "react-native"

import { attachmentText, sentHeading, withText, type Attachment } from "@/composer/draft"
import { attachmentOrigin, COPY_PATH, LINK_NOTE, SENT_UNDER, tokensLabel } from "@/composer/inspect"
import { useAttachmentTokens } from "@/headless/use-attachment-tokens"
import { linesLabel } from "@/composer/pastes"
import { BottomSheet, Buttons, SheetButton, SheetTitle } from "~/asks/controls"
import { DISCARD_QUESTION } from "~/composer/paste-editor"
import { copyText } from "~/ui/clipboard"
import { DetailRow } from "~/ui/detail-row"
import { icons } from "~/ui/icons"

const SAVE_LABEL = "Save"
const CANCEL_LABEL = "Cancel"
const CLOSE_LABEL = "Close"
const REMOVE_LABEL = "Remove"
const KEEP_LABEL = "Keep editing"
const DISCARD_LABEL = "Discard"
const PATH_LABEL = "Path"
const MAX_EDITOR_HEIGHT_CLASS = "max-h-96"
const META_SEPARATOR = " · "
const KIB = 1024
/** How long the estimate of edited text waits for typing to pause. */
const ESTIMATE_DELAY_MS = 400

function kibLabel(bytes: number): string {
  return `${Math.max(1, Math.round(bytes / KIB))} KiB`
}

/** The icon a chip and its sheet show for `attachment`. */
export function attachmentIcon(attachment: Attachment): LucideIcon {
  if (attachment.kind === "image") return icons.photos
  if (attachment.kind === "context") return attachment.source?.kind === "browser" ? icons.browser : icons.quote
  return attachment.kind === "resource" && attachment.block.type === "resource_link" ? icons.link : icons.file
}

/** What `attachment` sends: its text to edit, or what it links or holds.
 * `save` stores an edit and answers whether the draft took it; closing with
 * edits asks before dropping them. */
export function AttachmentSheet({ sessionId, attachment, locked, save, remove, onClose }: { sessionId: string; attachment: Attachment; locked: boolean; save: (attachment: Attachment) => boolean; remove: () => void; onClose: () => void }) {
  const original = attachmentText(attachment)
  const [text, setText] = useState(original ?? "")
  const [discarding, setDiscarding] = useState(false)
  const dirty = original !== null && text !== original
  const sent = useMemo(() => (original === null ? attachment : withText(attachment, text)), [attachment, original, text])
  const tokens = useAttachmentTokens(sessionId, sent, dirty ? ESTIMATE_DELAY_MS : 0)
  const heading = sentHeading(attachment)
  const link = attachment.kind === "resource" && attachment.block.type === "resource_link" ? attachment.block : null

  function close() {
    if (dirty) setDiscarding(true)
    else onClose()
  }

  function store() {
    if (!dirty || save(withText(attachment, text))) onClose()
  }

  const footer = discarding ? (
    <>
      <Text accessibilityRole="alert" className="text-sm text-foreground">{DISCARD_QUESTION}</Text>
      <Buttons>
        <SheetButton testID="attachment-keep" label={KEEP_LABEL} tone="primary" onPress={() => setDiscarding(false)} />
        <SheetButton testID="attachment-discard" label={DISCARD_LABEL} tone="destructive" onPress={onClose} />
      </Buttons>
    </>
  ) : (
    <Buttons>
      {original !== null && <SheetButton testID="attachment-save" label={SAVE_LABEL} tone="primary" disabled={locked || text.trim() === ""} onPress={store} />}
      <SheetButton testID="attachment-close" label={original === null ? CLOSE_LABEL : CANCEL_LABEL} onPress={onClose} />
      <SheetButton testID="attachment-remove" label={REMOVE_LABEL} tone="destructive" disabled={locked} onPress={remove} />
    </Buttons>
  )

  const blob = attachment.kind === "resource" && attachment.block.type === "resource" && "blob" in attachment.block.resource
  const meta = [attachmentOrigin(attachment), ...(original === null ? [] : [linesLabel(text)]), ...(blob ? [kibLabel(attachment.size)] : []), ...(tokens === null ? [] : [tokensLabel(tokens)])].join(META_SEPARATOR)

  return (
    <BottomSheet visible onClose={close} testID="attachment-sheet" footer={footer}
      header={<>
        <SheetTitle icon={attachmentIcon(attachment)}>{attachment.name}</SheetTitle>
        <Text className="text-xs text-muted-foreground">{meta}</Text>
      </>}>
      {heading && <Text selectable className="text-xs text-muted-foreground">{SENT_UNDER} <Text className="font-mono text-foreground">{heading}</Text></Text>}
      {original !== null && (
        <TextInput
          testID="attachment-text"
          accessibilityLabel={attachment.name}
          multiline
          autoCorrect={false}
          autoCapitalize="none"
          value={text}
          onChangeText={setText}
          className={`min-h-40 rounded-md border border-border px-3 py-2 font-mono text-sm text-foreground ${MAX_EDITOR_HEIGHT_CLASS}`}
        />
      )}
      {link && <>
        <Text className="text-sm text-foreground">{LINK_NOTE}</Text>
        <DetailRow label={PATH_LABEL} value={link.name} />
        <Buttons>
          <SheetButton testID="attachment-copy-path" label={COPY_PATH} onPress={() => void copyText(link.name)} />
        </Buttons>
      </>}
    </BottomSheet>
  )
}
