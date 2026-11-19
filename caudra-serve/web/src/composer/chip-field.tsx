import {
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

import { EMPTY_DRAFT, type Draft } from "@/composer/draft"
import { chipRanges, shouldFold, type ChipRange } from "@/composer/pastes"
import type { TokenRange } from "@/composer/suggestions"
import { PasteChips } from "#web/composer/paste-chips"
import { PasteEditor } from "#web/composer/paste-editor"
import { chipKey, copyChips, foldInto, snapSelection } from "#web/composer/paste-field"
import { useAnnouncer } from "#web/composer/use-announcer"
import { counted } from "#web/lib/clipboard"

import "#web/composer/composer.css"

export type Highlight = TokenRange | (ChipRange & { kind: "paste" })

/** What a screen reader hears when a paste folds into a chip. */
export function foldedText(lines: number): string {
  return `Pasted ${counted(lines, "line", "lines")}, folded. Enter on the chip edits it.`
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
  /** What the chips belong to. Another scope closes the editor. */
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

/** Paste chips for a field drawn over `Highlights`: folding, caret snapping,
 * chip keys, copy and cut, the click layer, the announcement, and the
 * editor, which edits only this field's draft. Its handlers go on the field,
 * and its nodes after it, inside the same positioned box. */
export function useChipField({ scope, field, backdrop, draft, current, setDraft, takeLarge, disabled = false }: ChipFieldOptions) {
  const [caret, setCaret] = useState<number | null>(null)
  const [editing, setEditing] = useState<{ scope: string; id: number } | null>(null)
  const [spoken, announce] = useAnnouncer()
  const keyed = useRef(false)
  const lastCaret = useRef<number | null>(null)
  const takePaste = useRef<(field: HTMLTextAreaElement, text: string, cancel: () => void) => void>(() => undefined)

  useEffect(() => setEditing(null), [scope])

  takePaste.current = (input, text, cancel) => {
    if (takeLarge?.(text)) cancel()
    else if (shouldFold(text)) {
      cancel()
      announce(foldedText(foldInto(input, current(), setDraft, text)))
    }
  }

  useEffect(() => {
    const input = field.current
    if (!input) return
    const pasted = (event: InputEvent) => {
      if (event.inputType !== "insertFromPaste" || !event.cancelable) return
      takePaste.current(input, event.dataTransfer?.getData("text/plain") || event.data || "", () => event.preventDefault())
    }
    input.addEventListener("beforeinput", pasted)
    return () => input.removeEventListener("beforeinput", pasted)
  }, [field])

  const open = (id: number) => {
    if (!disabled) setEditing({ scope, id })
  }
  const nodes: ReactNode = (
    <>
      {!disabled && <PasteChips backdrop={backdrop} field={field} draft={draft} open={open} />}
      <p className="sr-only" role="status" aria-atomic data-testid="paste-announcement">
        {spoken}
      </p>
    </>
  )
  const editor: ReactNode = editing?.scope === scope && (
    <PasteEditor key={`${editing.scope}:${editing.id}`} id={editing.id} draft={draft} field={field} setDraft={setDraft} close={() => setEditing(null)} />
  )

  return {
    caret,
    /** Whether the editor is open on one of this field's chips. */
    editing: editing?.scope === scope,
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
