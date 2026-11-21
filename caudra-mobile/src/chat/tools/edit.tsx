import { router } from "expo-router"
import { useContext, useMemo, useRef, useState } from "react"
import { ScrollView, Text, View } from "react-native"

import { brief, clipLines, type Budget, type Counted } from "@/chat/budget"
import { lineDiff, type Listing } from "@/chat/diff"
import {
  diffLines,
  fileEdits,
  fileKeys,
  MAX_DIFF_CHARS,
  NOT_APPLIED,
  NOTHING_WRITTEN,
  patchLines,
  PROPOSED,
  useEditView,
  writtenLines,
  writtenSize,
  type DiffLine,
  type Edit,
  type FileEdit,
  type KeyedFile,
  type LineKind,
} from "@/chat/tools/edit"
import { ServicesContext } from "@/chat/transcript"
import { moreLabel } from "@/headless/clipped"
import { NOTES } from "@/receipt/review"
import { MediaScopeContext } from "~/chat/media"
import { SessionCwd } from "~/chat/services"
import { BodyButton, LiveOutput, NotApplied, usePaged, type BodyProps } from "~/chat/tools/kit"
import { MONO } from "~/markdown/fonts"
import { changesHref } from "~/navigation/routes"

export const OPEN_FULL = "Open full"
const PARTIAL_PATCH = "Partial patch"
const BYTES_WRITTEN = "bytes written"
const LINE_CUT = "Line cut short"
const ELLIPSIS = "…"
const LINE_TINTS: Record<LineKind, string> = { added: "bg-emerald-500/10", removed: "bg-red-500/10", context: "", hunk: "" }
const LINE_COLOURS: Record<LineKind, string> = {
  added: "text-emerald-700 dark:text-emerald-300",
  removed: "text-red-700 dark:text-red-300",
  context: "text-foreground",
  hunk: "text-muted-foreground",
}
const LINE_MARKS: Record<LineKind, string> = { added: "+", removed: "-", context: " ", hunk: "@@" }
const COMPARED_KINDS = { same: "context", added: "added", removed: "removed" } as const satisfies Record<string, LineKind>
/** How many files a card shows before the reader asks for more. */
export const FILE_PAGE = 10
/** What a card shows of its changes at first, shared out among the files it
 * shows, each of which then grows a share at a time. */
export const CARD_BUDGET: Budget = { lines: 120, chars: 12 * 1024, lineChars: 1024 }

/** A line of a change and how long it is whole, so one the page cuts short can say so. */
type Measured = DiffLine & { whole: number }

/** `listing` with each line's whole length beside it, measured as it is read. */
function measured(listing: Counted<DiffLine>): Counted<Measured> {
  return {
    ...listing,
    lines: {
      *[Symbol.iterator]() {
        for (const line of listing.lines) yield { ...line, whole: line.text.length }
      },
    },
  }
}

/** The lines of a comparison as a patch draws them, each led by its mark, read as they are read. */
function comparedLines(listing: Listing): Counted<DiffLine> {
  return {
    ...listing,
    lines: {
      *[Symbol.iterator]() {
        for (const line of listing.lines) {
          const kind = COMPARED_KINDS[line.kind]
          yield { kind, line: null, text: `${LINE_MARKS[kind]}${line.text}` }
        }
      },
    },
  }
}

/** One line of a change, coloured by what it does, and marked where the page
 * cut it short. A numbered line carries its number and its mark, as a patch
 * line carries its own mark. */
function LineRow({ line, numbered }: { line: Measured; numbered: boolean }) {
  return (
    <View testID={`diff-${line.kind}`} className={`flex-row px-2 ${LINE_TINTS[line.kind]}`}>
      {numbered && (
        <Text style={MONO} className="w-12 pr-2 text-right text-xs text-muted-foreground">
          {line.line ?? ""}
        </Text>
      )}
      <Text selectable style={MONO} className={`text-xs ${LINE_COLOURS[line.kind]}`}>
        {numbered ? `${LINE_MARKS[line.kind]} ${line.text}` : line.text}
      </Text>
      {line.text.length < line.whole && (
        <Text testID="line-cut" accessibilityLabel={LINE_CUT} className="text-xs text-muted-foreground">
          {ELLIPSIS}
        </Text>
      )}
    </View>
  )
}

/** The lines of a change, read only as far as `budget` and the pages the
 * reader asked for go, scrolling sideways together. */
function DiffLines({ listing, numbered, budget }: { listing: Counted<DiffLine>; numbered: boolean; budget: Budget }) {
  const [pages, setPages] = useState(1)
  const { shown, hidden, uncounted } = useMemo(() => clipLines(measured(listing), pages, budget), [listing, pages, budget])
  const more = moreLabel(hidden, uncounted)
  return (
    <View className="gap-1">
      <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="py-1">
        <View>
          {shown.map((line, index) => (
            <LineRow key={index} line={line} numbered={numbered} />
          ))}
        </View>
      </ScrollView>
      {more !== null && <BodyButton label={more} onPress={() => setPages(pages + 1)} />}
    </View>
  )
}

/** One file's change, proposed while the call is written and applied once it
 * ran: the server's diff of it hunk by hunk, and without one the patch the
 * call reported, the lines a new file holds, or the `summary` a diff came
 * with. Until the server's diff arrives, the patch this file was proposed
 * with shows, still called proposed, else that the diff loads: the card keys
 * each file by its path, so a proposal never shows under another file's
 * name. A change that did not land stays proposed and says so. */
function FileChange({ edit, summary, budget }: { edit: FileEdit; summary?: string; budget: Budget }) {
  const { editDiff } = useContext(ServicesContext)
  const live = useContext(LiveOutput)
  const notApplied = useContext(NotApplied)
  const proposal = useRef<string | null>(null)
  const { path, before = "", lines, patch } = edit
  if (live && patch !== undefined) proposal.current = patch
  const size = lines ? writtenSize(lines, MAX_DIFF_CHARS) : before.length + (edit.after?.length ?? 0) + (patch?.length ?? 0)
  const oversized = size > MAX_DIFF_CHARS
  const after = useMemo(() => edit.after ?? (lines && !oversized ? lines.join("\n") : ""), [edit.after, lines, oversized])
  const landed = !live && !notApplied
  const view = useEditView(editDiff, oversized || !landed ? null : patch === undefined ? { path, before, after } : { patch })
  const proposed = view === undefined ? proposal.current : null
  const shown = useMemo(() => {
    if (view) return { listing: diffLines(view), numbered: true }
    if (view === undefined) return proposed === null ? null : { listing: patchLines(proposed), numbered: false }
    if (patch !== undefined) return { listing: patchLines(patch), numbered: false }
    if (before === "") return { listing: writtenLines(lines ?? after), numbered: true }
    if (oversized || summary === undefined) return { listing: writtenLines(after, "context"), numbered: true }
    return { listing: patchLines(summary), numbered: false }
  }, [view, proposed, patch, oversized, before, after, lines, summary])
  const state = !landed ? (notApplied ? NOT_APPLIED : PROPOSED) : proposed !== null ? PROPOSED : null
  return (
    <View testID="file-change" className="gap-1">
      <View className="flex-row flex-wrap items-center gap-2">
        <Text selectable style={MONO} className="text-xs text-foreground">{path}</Text>
        {edit.additions !== undefined && <Text className="text-xs text-emerald-700 dark:text-emerald-300">+{edit.additions}</Text>}
        {edit.deletions !== undefined && <Text className="text-xs text-red-700 dark:text-red-300">−{edit.deletions}</Text>}
        {edit.truncated && <Text className="text-xs text-muted-foreground">{PARTIAL_PATCH}</Text>}
        {state !== null && <Text testID="change-state" className="text-xs text-muted-foreground">{state}</Text>}
      </View>
      {shown !== null ? (
        <DiffLines listing={shown.listing} numbered={shown.numbered} budget={budget} />
      ) : (
        <Text testID="diff-loading" className="text-xs text-muted-foreground">{NOTES.loadingDiff}</Text>
      )}
    </View>
  )
}

/** A change an agent sent as plain ACP content, with no structured output:
 * the file's old and new text compared line by line, drawn as an edit card draws a patch. */
export function ContentDiff({ path, oldText, newText }: { path: string; oldText?: string | null; newText: string }) {
  const listing = useMemo(() => comparedLines(lineDiff(oldText ?? "", newText)), [oldText, newText])
  return (
    <View testID="content-diff" className="gap-1">
      <Text selectable style={MONO} className="text-xs text-foreground">{brief(path)}</Text>
      <DiffLines listing={listing} numbered={false} budget={CARD_BUDGET} />
    </View>
  )
}

/** The way to the session's changes, where a diff shows whole. */
function OpenFull() {
  const scope = useContext(MediaScopeContext)
  if (scope === null) return null
  return <BodyButton label={OPEN_FULL} onPress={() => router.push(changesHref(scope.node, scope.session))} />
}

/** A key for each of the `files` shown that stays with its file as the list
 * changes, so what a file showed never shows under another's name. While
 * `paged` says more files than these exist, now or the time before, a file
 * named another way could be one not shown, so only the same path keeps its key. */
function useFileKeys(files: readonly FileEdit[], paged: boolean): readonly string[] {
  const cwd = useContext(SessionCwd)
  const known = useRef<{ files: readonly KeyedFile[]; paged: boolean }>({ files: [], paged: false })
  return useMemo(() => {
    const keyed = fileKeys(files.map((file) => file.path), known.current.files, cwd, !paged && !known.current.paged)
    known.current = { files: keyed, paged }
    return keyed.map((file) => file.key)
  }, [files, paged, cwd])
}

/** Every kind of file change: an edit, a new file, a patch over many files,
 * proposed or applied, each file kept by its path, so a proposed patch
 * becomes the applied diff or new file in place. A patch the host says it
 * did not write stays the proposal it was. The card shows a page of its
 * files, keyed only as they show, and a bounded start of each, the card's
 * share of lines and characters split among them. A change that landed
 * opens whole in the session's changes. */
export function EditBody({ value }: BodyProps<Edit>) {
  const files = useMemo(() => fileEdits(value), [value])
  const { shown, more } = usePaged(files, FILE_PAGE)
  const keys = useFileKeys(shown, shown.length < files.length)
  const inherited = useContext(NotApplied)
  const live = useContext(LiveOutput)
  const unwritten = "applied" in value && value.applied === false
  const sharing = Math.min(files.length, FILE_PAGE)
  const budget = useMemo<Budget>(
    () => ({ lines: Math.max(1, Math.floor(CARD_BUDGET.lines / sharing)), chars: Math.floor(CARD_BUDGET.chars / sharing), lineChars: CARD_BUDGET.lineChars }),
    [sharing]
  )
  return (
    <NotApplied value={inherited || unwritten}>
      {unwritten && <Text testID="nothing-written" className="text-sm text-muted-foreground">{NOTHING_WRITTEN}</Text>}
      {"byte_count" in value && <Text className="text-xs text-muted-foreground">{`${value.byte_count.toLocaleString()} ${BYTES_WRITTEN}`}</Text>}
      {shown.map((file, index) => (
        <FileChange key={keys[index]} edit={file} summary={"summary" in value ? value.summary : undefined} budget={budget} />
      ))}
      {more}
      {!live && !inherited && !unwritten && <OpenFull />}
    </NotApplied>
  )
}
