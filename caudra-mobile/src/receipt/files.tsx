import { useCallback, useState } from "react"
import { Pressable, Text, View } from "react-native"
import type { ChangeView } from "@/acp/changes"
import { hunkPreviews } from "@/receipt/turn"
import { NOTES } from "@/receipt/review"
import { useApp } from "@/store"
import { summaryBlock } from "@/workbench/summary"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { useRead } from "./read"

/** A file's text hunks, or for a drawing or a workbook, its changes told as text. */
type Diff = { edits: ChangeView[]; incomplete: boolean; summary?: string }
type FileProps = { path: string; revision: string; load: () => Promise<Diff>; draft: (text: string) => void }

function Hunks({ path, revision, load, draft }: FileProps) {
  const [read] = useState(() => load)
  const result = useRead(read)
  if (!result?.value) return <Notice tone={result?.error ? "danger" : "info"} text={result?.error ?? NOTES.loadingDiff} />
  const { summary } = result.value
  if (summary !== undefined) return <Pressable accessibilityRole="button" accessibilityLabel={`${NOTES.askAboutChanges} in ${path}`} className="gap-1 rounded bg-muted p-2" onPress={() => draft(summaryBlock(path, summary))}>
    <Text className="text-sm font-medium text-foreground">{NOTES.askAboutChanges}</Text>
    <Text className="font-mono text-xs text-foreground" testID="receipt-summary">{summary}</Text>
  </Pressable>
  const hunks = result.value.edits.flatMap(hunkPreviews)
  return <>
    {hunks.map(({ line, side, text }, index) => <Pressable key={index} accessibilityRole="button" accessibilityHint={text.split("\n", 1)[0]} accessibilityLabel={`${NOTES.fix} for ${path} at line ${line}`} className="gap-1 rounded bg-muted p-2" onPress={() => draft(`Fix this change in ${path}:${line} (${side} side, ${revision}).\n${text}`)}>
      <Text className="text-sm font-medium text-foreground">Line {line} · {NOTES.fix}</Text>
      <Text className="font-mono text-xs text-foreground">{text}</Text>
    </Pressable>)}
    {result.value.incomplete || !hunks.length ? <Notice tone={result.value.incomplete ? "warning" : "info"} text={result.value.incomplete ? NOTES.incomplete : NOTES.noHunks} /> : null}
  </>
}

export function ReceiptFile({ label, ...props }: FileProps & { label: string }) {
  const [open, setOpen] = useState(false)
  return <View className="gap-1">
    <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} className="min-h-11 flex-row items-center gap-2" onPress={() => setOpen(!open)}>
      <Icon icon={open ? icons.down : icons.forward} size="sm" className="text-muted-foreground" />
      <Text className="shrink text-foreground">{label}</Text>
    </Pressable>
    {open && <Hunks key={`${props.revision}:${props.path}`} {...props} />}
  </View>
}

export function TurnFiles({ session, message, draft }: { session: string; message: string; draft: FileProps["draft"] }) {
  const changes = useApp(state => state.sessionChanges)
  const diff = useApp(state => state.changeDiff)
  const result = useRead(useCallback(() => changes(session, { messageId: message }), [changes, session, message]))
  if (!result?.value) return <Notice tone={result?.error ? "danger" : "info"} text={result?.error ? `${NOTES.unknown} · ${result.error}` : NOTES.loadingChanges} />
  const turn = result.value.turns.find(turn => turn.messageId === message)
  return <View>
    {!turn?.files.length && <Notice text={NOTES.noChanges} />}
    {turn?.files.map(file => <ReceiptFile key={file.path} path={file.path} label={`${file.path}  +${file.additions} −${file.deletions}`} revision={`turn ${message}`} draft={draft} load={async () => {
      const read = await diff(session, message, file.path)
      return { edits: read.edits.filter(edit => edit.type === "shown"), incomplete: read.truncated || read.edits.some(edit => edit.type === "tooLarge") }
    }} />)}
    {(turn?.mayMissEdits || !!turn?.omittedFiles) && <Notice tone="warning" text={NOTES.missingChanges} />}
  </View>
}
