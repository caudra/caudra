import { useCallback, useState } from "react"
import { Pressable, Text, View } from "react-native"
import type { ChangeView } from "@/acp/changes"
import { hunkPreviews } from "@/receipt/turn"
import { NOTES } from "@/receipt/review"
import { useApp } from "@/store"
import { useRead } from "./read"

type Diff = { edits: ChangeView[]; incomplete: boolean }
type FileProps = { path: string; revision: string; load: () => Promise<Diff>; draft: (text: string) => void }

function Hunks({ path, revision, load, draft }: FileProps) {
  const [read] = useState(() => load)
  const result = useRead(read)
  if (!result?.value) return <Text className="text-muted-foreground">{result?.error ?? NOTES.loadingDiff}</Text>
  const hunks = result.value.edits.flatMap(hunkPreviews)
  return <>
    {hunks.map(({ line, side, text }, index) => <Pressable key={index} accessibilityRole="button" accessibilityHint={text.split("\n", 1)[0]} accessibilityLabel={`${NOTES.fix} for ${path} at line ${line}`} className="gap-1 rounded bg-muted p-2" onPress={() => draft(`Fix this change in ${path}:${line} (${side} side, ${revision}).\n${text}`)}>
      <Text className="text-sm font-medium text-foreground">Line {line} · {NOTES.fix}</Text>
      <Text className="font-mono text-xs text-foreground">{text}</Text>
    </Pressable>)}
    {result.value.incomplete || !hunks.length ? <Text className="text-muted-foreground">{result.value.incomplete ? NOTES.incomplete : NOTES.noHunks}</Text> : null}
  </>
}

export function ReceiptFile({ label, ...props }: FileProps & { label: string }) {
  const [open, setOpen] = useState(false)
  return <View className="gap-1">
    <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} className="min-h-11 justify-center" onPress={() => setOpen(!open)}><Text className="text-foreground">{label}</Text></Pressable>
    {open && <Hunks key={`${props.revision}:${props.path}`} {...props} />}
  </View>
}

export function TurnFiles({ session, message, draft }: { session: string; message: string; draft: FileProps["draft"] }) {
  const changes = useApp(state => state.sessionChanges)
  const diff = useApp(state => state.changeDiff)
  const result = useRead(useCallback(() => changes(session, { messageId: message }), [changes, session, message]))
  if (!result?.value) return <Text className="text-muted-foreground">{result?.error ? `${NOTES.unknown} · ${result.error}` : NOTES.loadingChanges}</Text>
  const turn = result.value.turns.find(turn => turn.messageId === message)
  return <View>
    {!turn?.files.length && <Text className="text-muted-foreground">{NOTES.noChanges}</Text>}
    {turn?.files.map(file => <ReceiptFile key={file.path} path={file.path} label={`${file.path}  +${file.additions} −${file.deletions}`} revision={`turn ${message}`} draft={draft} load={async () => {
      const read = await diff(session, message, file.path)
      return { edits: read.edits.filter(edit => edit.type === "shown"), incomplete: read.truncated || read.edits.some(edit => edit.type === "tooLarge") }
    }} />)}
    {(turn?.mayMissEdits || !!turn?.omittedFiles) && <Text className="text-muted-foreground">{NOTES.missingChanges}</Text>}
  </View>
}
