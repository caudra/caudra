import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
  type RefObject,
  type SyntheticEvent,
  type UIEvent
} from "react"
import { toast } from "sonner"

import { EMPTY_DRAFT, type Draft } from "@/composer/draft"
import { chipRanges, holdsChip, linesLabel, shouldFold, type ChipRange } from "@/composer/pastes"
import type { TokenRange } from "@/composer/suggestions"
import { PasteChips } from "#web/composer/paste-chips"
import { PasteEditor } from "#web/composer/paste-editor"
import { chipKey, copyChips, foldInto, snapSelection, widenSelection } from "#web/composer/paste-field"
import { useAnnouncer } from "#web/composer/use-announcer"

import "#web/composer/composer.css"

export type Highlight = TokenRange | (ChipRange & { kind: "paste" })

/** What a screen reader hears when a paste of `text` folds into a chip. */
export function foldedText(text: string): string {
  return `Pasted ${linesLabel(text)} as a chip. Press Enter at its start to edit it.`
}

/** `tokens` with `draft`'s chips among them, dropping any token a chip covers. */
export function withChips(draft: Draft, tokens: TokenRange[]): Highlight[] {
  const chips = chipRanges(draft)
  if (chips.length === 0) return tokens
  return [
    ...chips.map((chip) => ({ ...chip, kind: "paste" as const })),
    ...tokens.filter((token) => !chips.some((chip) => chip.start < token.end && token.start < chip.end))
  ].sort((a, b) => a.start - b.start)
}

/** The draft's text drawn under the transparent field, with its tokens marked.
 * The chip a collapsed `caret` starts is the focused one. */
export function Highlights({ text, tokens, caret, ref }: { text: string; tokens: Highlight[]; caret: number | null; ref: Ref<HTMLDivElement> }) {
  return (
    <div ref={ref} className="composer-backdrop" aria-hidden dir="auto">
      {tokens.map((token, index) => [
        text.slice(tokens[index - 1]?.end ?? 0, token.start),
        <mark
          key={token.start}
          data-kind={token.kind}
          data-paste-id={token.kind === "paste" ? token.id : undefined}
          data-start={token.kind === "paste" ? token.start : undefined}
          data-end={token.kind === "paste" ? token.end : undefined}
          data-focused={token.kind === "paste" && token.start === caret ? "" : undefined}
        >
          {text.slice(token.start, token.end)}
        </mark>
      ])}
      {text.slice(tokens.at(-1)?.end ?? 0)}{" "}
    </div>
  )
}

/** A draft kept in component state that reads back at once after each set,
 * as a fold needs: its paste is set just before the label's input event. */
export function useLocalDraft(): [Draft, () => Draft, (draft: Draft) => void] {
  const [draft, setShown] = useState(EMPTY_DRAFT)
  const latest = useRef(draft)
  return [
    draft,
    () => latest.current,
    (next) => {
      latest.current = next
      setShown(next)
    }
  ]
}

export interface ChipFieldOptions {
  /** Whose draft the field edits: the session, and which of its drafts, the
   * main one, the side question's, or a queued prompt open for editing.
   * Another scope closes the editor without writing anything. */
  scope: string
  field: RefObject<HTMLTextAreaElement | null>
  backdrop: RefObject<HTMLDivElement | null>
  /** The draft as it stands, shown. */
  draft: Draft
  /** The draft as it stands, read at once after `setDraft`. */
  current: () => Draft
  setDraft: (draft: Draft) => void
  /** Takes a paste of 32 KiB or more instead of folding it. */
  takeLarge?: (text: string) => boolean
  /** No chip opens or shows its buttons. */
  disabled?: boolean
}

/** The chip open in the editor, at the place it was opened from. */
interface Target {
  scope: string
  chip: ChipRange
}

/** Paste chips for a field drawn over `Highlights`: folding, caret snapping,
 * chip keys, copy and cut, the click layer, the announcement, and the
 * editor, which edits only this field's draft. `fieldRef` goes on the field
 * with its handlers, and its nodes after it, inside the same positioned box. */
export function useChipField({ scope, field, backdrop, draft, current, setDraft, takeLarge, disabled = false }: ChipFieldOptions) {
  const [caret, setCaret] = useState<number | null>(null)
  const [editing, setEditing] = useState<Target | null>(null)
  const [spoken, announce] = useAnnouncer()
  const keyed = useRef(false)
  const lastCaret = useRef<number | null>(null)
  const liveScope = useRef(scope)
  const takePaste = useRef<(field: HTMLTextAreaElement, text: string, cancel: () => void) => void>(() => undefined)

  useEffect(() => setEditing(null), [scope])

  liveScope.current = scope
  takePaste.current = (input, text, cancel) => {
    widenSelection(input, current())
    if (takeLarge?.(text)) cancel()
    else if (shouldFold(text)) {
      cancel()
      const folded = foldInto(input, current(), setDraft, text)
      if (typeof folded === "string") toast.error(folded)
      else announce(foldedText(folded.text))
    }
  }

  const fieldRef = useCallback(
    (input: HTMLTextAreaElement | null) => {
      field.current = input
      if (!input) return
      const pasted = (event: InputEvent) => {
        if (event.inputType !== "insertFromPaste" || !event.cancelable) return
        takePaste.current(input, event.dataTransfer?.getData("text/plain") || event.data || "", () => event.preventDefault())
      }
      input.addEventListener("beforeinput", pasted)
      return () => {
        input.removeEventListener("beforeinput", pasted)
        if (field.current === input) field.current = null
      }
    },
    [field]
  )

  const open = (chip: ChipRange) => {
    if (!disabled) setEditing({ scope, chip })
  }
  const nodes: ReactNode = (
    <>
      {!disabled && <PasteChips backdrop={backdrop} field={field} draft={draft} open={open} />}
      <p className="sr-only" role="status" aria-atomic data-testid="paste-announcement">
        {spoken}
      </p>
    </>
  )
  const target = editing?.scope === scope ? editing : null
  const editor: ReactNode = target && (
    <PasteEditor
      key={`${target.scope}:${target.chip.id}:${target.chip.start}`}
      chip={target.chip}
      draft={draft}
      field={field}
      live={() => liveScope.current === target.scope && holdsChip(current(), target.chip)}
      setDraft={setDraft}
      close={() => setEditing(null)}
    />
  )

  return {
    caret,
    /** Whether the editor is open on one of this field's chips. */
    editing: target !== null,
    fieldRef,
    nodes,
    editor,
    /** Handles a chip's own key, answering whether it did. */
    onKeyDown: (event: KeyboardEvent<HTMLTextAreaElement>) => {
      keyed.current = true
      return chipKey(event, event.currentTarget, current(), open)
    },
    onSelect: (event: SyntheticEvent<HTMLTextAreaElement>) => {
      const input = event.currentTarget
      const previous = lastCaret.current
      snapSelection(input, current(), keyed.current && previous !== null ? (input.selectionStart > previous ? "forward" : "backward") : "nearest")
      const { selectionStart: start, selectionEnd: end } = input
      lastCaret.current = start === end ? start : null
      setCaret(lastCaret.current)
    },
    onPointerDown: () => {
      keyed.current = false
    },
    onBlur: () => setCaret(null),
    onPaste: (event: ClipboardEvent<HTMLTextAreaElement>) =>
      takePaste.current(event.currentTarget, event.clipboardData.getData("text/plain"), () => event.preventDefault()),
    onCopy: (event: ClipboardEvent<HTMLTextAreaElement>) => copyChips(event, event.currentTarget, current(), false),
    onCut: (event: ClipboardEvent<HTMLTextAreaElement>) => copyChips(event, event.currentTarget, current(), true),
    onScroll: (event: UIEvent<HTMLTextAreaElement>) => {
      if (backdrop.current) backdrop.current.scrollTop = event.currentTarget.scrollTop
    }
  }
}
