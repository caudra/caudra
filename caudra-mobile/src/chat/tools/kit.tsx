import { createContext, useContext, useMemo, useState, type ReactNode } from "react"
import { Pressable, ScrollView, Text, View } from "react-native"

import { SUMMARY_CHARS } from "@/chat/budget"
import { isContainer } from "@/chat/json-tree"
import { brackets, folds, FORMAT_FAILED, formatted, isLarge, keyLabel, leafText, MORE_ROWS, OPEN_LEVELS, ROW_BUDGET, showWhole, tally, toggle, visibleRows, type TreeRow } from "@/chat/json-tree-rows"
import type { Runner } from "@/chat/tools/nested"
import { moreEntries, PAGE_ENTRIES } from "@/chat/tools/output"
import { useOpen } from "@/chat/tools/pins"
import { useLiveTail } from "@/chat/transcript"
import { useClippedText } from "@/headless/clipped"
import { useFoldKey } from "~/chat/services"
import { CLOSED_MARK, Fold, OPEN_MARK } from "~/chat/tools/line"
import { CodeBlock } from "~/markdown/code-block"
import { MONO } from "~/markdown/fonts"
import { LinkText, useFileOpener } from "~/markdown/markdown"
import { nativeNotifier } from "~/servers/notifier"
import { COPY, copyText } from "~/ui/clipboard"

export const MUTED = "text-xs text-muted-foreground"
export const BODY = "text-sm text-foreground"
export const CARD = "gap-1 rounded-md border border-border p-2"
export const WORD_SEPARATOR = " · "
const NO_OUTPUT = "No output"
const TAIL_LINES = 8
const TAIL_CHARS = 2000
const LINE_END = /\n$/
const JSON_INDENT = 12
const KEY_SEPARATOR = ": "
const COMMA = ","

/** Set around a call's output while it is still being written, which the server is not asked to diff yet. */
export const LiveOutput = createContext(false)

/** Set around the output of a call whose change did not land: it failed, was
 * stopped or denied, or ended with only the preview of what it would write. */
export const NotApplied = createContext(false)

/** Whether the header over a body already says how its command exited, as
 * every header does but the one over an output loaded later. */
export const ExitInHeader = createContext(true)

/** The call whose body the folds inside belong to, so each keeps whether it is open under that call. */
export const BodyFold = createContext("")

/** What every body is drawn with: its output's value, how deep it sits under
 * other calls, the call whose output it is as the runner of calls of its own,
 * and the input of that call, where one is known. */
export interface BodyProps<V> {
  value: V
  depth: number
  runner?: Runner
  input?: unknown
}

/** Text as it was printed, a page at a time, scrolling sideways. */
export function TextBlock({ text }: { text: string }) {
  const { shown, more, showMore } = useClippedText(text)
  return (
    <View className="gap-1">
      <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="p-2">
        <Text selectable style={MONO} className="text-xs text-foreground">
          {shown === "" ? NO_OUTPUT : shown}
        </Text>
      </ScrollView>
      {more !== null && (
        <Pressable testID="tool-show-more" onPress={showMore} className="min-h-8 justify-center">
          <Text className="text-xs text-primary">{more}</Text>
        </Pressable>
      )}
    </View>
  )
}

/** Prose a page at a time, as it wraps, with the offer of the rest under it. */
export function BoundedText({ text, className = BODY }: { text: string; className?: string }) {
  const { shown, more, showMore } = useClippedText(text)
  return (
    <>
      <Text selectable className={className}>{shown}</Text>
      {more !== null && <BodyButton label={more} onPress={showMore} />}
    </>
  )
}

export function Caption({ children }: { children: ReactNode }) {
  return <Text className="text-xs font-medium text-muted-foreground">{children}</Text>
}

/** A button under a body that does what it says, as wide as its words and as tall as a finger. */
export function BodyButton({ label, disabled = false, onPress }: { label: string; disabled?: boolean; onPress: () => void }) {
  return (
    <Pressable accessibilityRole="button" disabled={disabled} onPress={onPress} className="min-h-11 justify-center self-start">
      <Text className={`text-sm ${disabled ? "text-muted-foreground" : "text-primary"}`}>{label}</Text>
    </Pressable>
  )
}

/** The first `page` entries of `entries` and each page after them the reader asked for, and the offer of the rest while any remain. */
export function usePaged<T>(entries: readonly T[], page = PAGE_ENTRIES): { shown: readonly T[]; more: ReactNode } {
  const [limit, setLimit] = useState(page)
  const remaining = entries.length - limit
  const shown = useMemo(() => (remaining > 0 ? entries.slice(0, limit) : entries), [entries, limit, remaining])
  return {
    shown,
    more: remaining > 0 && <BodyButton label={moreEntries(remaining)} onPress={() => setLimit(limit + page)} />,
  }
}

/** `entries` a page at a time, with the offer of the rest under them. */
export function Entries<T>({ entries, children }: { entries: readonly T[]; children: (entry: T, index: number) => ReactNode }) {
  const { shown, more } = usePaged(entries)
  return (
    <>
      {shown.map(children)}
      {more}
    </>
  )
}

/** A line that opens to what it holds, one level deeper, kept open or
 * closed under `id` within the call whose body holds it. */
export function Details({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  const [open, setOpen] = useOpen(useFoldKey(`${useContext(BodyFold)}/${id}`), false)
  return (
    <Fold line={<Text className="min-w-0 flex-1 text-sm text-foreground">{title}</Text>} open={open} toggle={() => setOpen(!open)}>
      <View className="ml-5 gap-1">{children}</View>
    </Fold>
  )
}

/** Code a page at a time, numbered from `startLine` where it is given, its copy the whole of it. */
export function PagedCode({ text, language, startLine }: { text: string; language?: string; startLine?: number }) {
  const { shown, more, showMore } = useClippedText(text)
  return (
    <View className="gap-1">
      <CodeBlock text={shown} copy={text} language={language} startLine={startLine} />
      {more !== null && <BodyButton label={more} onPress={showMore} />}
    </View>
  )
}

function indent(depth: number) {
  return { paddingLeft: depth * JSON_INDENT }
}

/** A value's row, which opens and closes on a tap where it holds anything,
 * and a long string cut to a summary until the reader asks for all of it. */
function JsonNode({ row, onToggle }: { row: TreeRow; onToggle: () => void }) {
  const [whole, setWhole] = useState(false)
  const { value, open } = row
  const key = row.path.at(-1)
  const long = typeof value === "string" && value.length > SUMMARY_CHARS
  return (
    <View testID="json-row" style={indent(row.path.length)}>
      <Pressable disabled={open === undefined} accessibilityRole={open === undefined ? undefined : "button"} accessibilityState={open === undefined ? undefined : { expanded: open }} onPress={onToggle} className="min-h-6 flex-row items-start gap-1">
        <Text className={`w-3 ${MUTED}`}>{open === undefined ? "" : open ? OPEN_MARK : CLOSED_MARK}</Text>
        <Text selectable style={MONO} className="min-w-0 flex-1 text-xs text-foreground">
          {key !== undefined && keyLabel(key) + KEY_SEPARATOR}
          {isContainer(value) ? brackets(row) : leafText(value)}
          {!open && row.comma && COMMA}
          {open === false && <Text className="text-muted-foreground">{` ${tally(row)}`}</Text>}
        </Text>
      </Pressable>
      {long && (whole ? <TextBlock text={JSON.stringify(value)} /> : <BodyButton label={showWhole(value.length)} onPress={() => setWhole(true)} />)}
    </View>
  )
}

/** A JSON value as punctuated rows that open and close, a small value two
 * levels open and a large one only its root, with a row budget shared by all
 * its open branches. Only a copy formats the whole of it. */
export function JsonBlock({ value }: { value: unknown }) {
  const [fold, setFold] = useState(() => folds(isLarge(value) ? 0 : OPEN_LEVELS))
  const [pages, setPages] = useState<ReadonlyMap<string, number>>(() => new Map())
  const [budget, setBudget] = useState(ROW_BUDGET)
  const { rows, more } = useMemo(() => visibleRows(value, { fold, pages, pageSize: PAGE_ENTRIES, budget }), [value, fold, pages, budget])
  const copy = () => {
    const text = formatted(value)
    if (text === undefined) nativeNotifier.error(FORMAT_FAILED)
    else void copyText(text)
  }
  return (
    <View testID="json-block" className="gap-1">
      <View className="rounded-md bg-muted p-2">
        {rows.map((row) => {
          const key = row.kind + row.id
          switch (row.kind) {
            case "close":
              return (
                <Text key={key} style={[MONO, indent(row.path.length)]} className="pl-4 text-xs text-foreground">
                  {(Array.isArray(row.value) ? "]" : "}") + (row.comma ? COMMA : "")}
                </Text>
              )
            case "more":
              return (
                <View key={key} style={indent(row.path.length + 1)}>
                  <BodyButton label={moreEntries(row.count)} onPress={() => setPages(new Map(pages).set(row.id, (pages.get(row.id) ?? 1) + 1))} />
                </View>
              )
            case "node":
              return <JsonNode key={key} row={row} onToggle={() => setFold(toggle(fold, row))} />
          }
        })}
      </View>
      {more && <BodyButton label={MORE_ROWS} onPress={() => setBudget(budget + ROW_BUDGET)} />}
      <BodyButton label={COPY} onPress={copy} />
    </View>
  )
}

/** A file the session named, opened in the editor on a tap where the chat knows its session. */
export function FileLink({ path, line, children = path }: { path: string; line?: number; children?: ReactNode }) {
  const openFile = useFileOpener()
  return (
    <Text selectable={!openFile} style={MONO} className="text-xs text-foreground">
      <LinkText open={openFile && (() => openFile(path, line))}>{children}</LinkText>
    </Text>
  )
}

/** The last lines the call `child`, run by the call whose row is `id`, printed while it runs. */
export function LiveTail({ id, child }: { id: string; child: string }) {
  const tail = useLiveTail(id, child)
  if (tail === "") return null
  const shown = tail.replace(LINE_END, "").split("\n").slice(-TAIL_LINES).join("\n").slice(-TAIL_CHARS)
  return (
    <Text testID="live-tail" style={MONO} className="rounded-md bg-muted p-2 text-xs text-muted-foreground">
      {shown}
    </Text>
  )
}
