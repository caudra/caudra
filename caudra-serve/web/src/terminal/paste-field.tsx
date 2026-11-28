import { XIcon } from "lucide-react"
import type { Ref } from "react"

import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { CANCEL_PASTE, PASTE_FIELD } from "#web/terminal/clipboard"

const PLAIN_TEXT = "text/plain"
const ESCAPE = "Escape"

/**
 * A field to paste into where the page may not read the clipboard, as over plain HTTP: the browser still pastes into
 * a field. Whatever lands in it, pasted or put there by a keyboard app, goes to `onPaste` instead.
 */
export function PasteField({ ref, hint, onPaste, onClose }: { ref: Ref<HTMLTextAreaElement>; hint: string; onPaste: (text: string) => void; onClose: () => void }) {
  return (
    <div className="flex shrink-0 items-start gap-1 border-t bg-background p-1">
      <Textarea
        ref={ref}
        autoFocus
        aria-label={PASTE_FIELD}
        placeholder={hint}
        rows={1}
        className="min-h-11 resize-none font-mono"
        onPaste={(event) => {
          event.preventDefault()
          const text = event.clipboardData.getData(PLAIN_TEXT)
          if (text) onPaste(text)
        }}
        onChange={(event) => {
          if (event.target.value && !(event.nativeEvent as InputEvent).isComposing) onPaste(event.target.value)
        }}
        onKeyDown={(event) => {
          if (event.key !== ESCAPE) return
          event.preventDefault()
          event.stopPropagation()
          onClose()
        }}
      />
      <Button type="button" variant="ghost" size="icon" aria-label={CANCEL_PASTE} title={CANCEL_PASTE} className="size-11 shrink-0" data-keeps-keyboard onClick={onClose}>
        <XIcon />
      </Button>
    </div>
  )
}
