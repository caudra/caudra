import { useCallback, useMemo, useState } from "react"
import { FlatList, Pressable, ScrollView, Text, View } from "react-native"

import type { workbenchClient } from "@/workbench/client"
import type { DiffQuery, FileDiff } from "@/workbench/schema"
import { summarized } from "@/workbench/summary"
import { useRead } from "~/receipt/read"
import { Notice } from "~/ui/notice"
import { diffLines, plural, TEXT, type DiffLine } from "./model"

type Client = ReturnType<typeof workbenchClient>
type Read = { kind: "diff"; diff: FileDiff } | { kind: "summary"; text: string }

const LINE_CLASSES = {
  context: "",
  added: "bg-emerald-500/15",
  removed: "bg-red-500/15",
} as const
const SIGNS = { context: " ", added: "+", removed: "-" } as const

function LineView({ line, onUnfold }: { line: DiffLine; onUnfold: (key: string) => void }) {
  switch (line.kind) {
    case "hunk": return <Text className="bg-muted px-2 py-1 font-mono text-xs text-muted-foreground">{line.text}</Text>
    case "fold": return <Pressable accessibilityRole="button" onPress={() => onUnfold(line.key)} className="min-h-11 justify-center bg-muted/50 px-2 active:bg-accent">
      <Text className="font-mono text-xs text-primary">{`⋯ ${plural(line.count, "unchanged line")}`}</Text>
    </Pressable>
    default: return <View className={`flex-row ${LINE_CLASSES[line.kind]}`}>
      <Text className="w-10 pr-1 text-right font-mono text-xs text-muted-foreground">{line.new ?? line.old}</Text>
      <Text selectable className="min-w-0 flex-1 font-mono text-xs text-foreground">{`${SIGNS[line.kind]} ${line.text}`}</Text>
    </View>
  }
}

function Lines({ diff }: { diff: FileDiff }) {
  const [opened, setOpened] = useState<ReadonlySet<string>>(() => new Set())
  const lines = useMemo(() => diffLines(diff, opened), [diff, opened])
  const unfold = useCallback((key: string) => setOpened(previous => new Set(previous).add(key)), [])
  if (diff.binary) return <Notice className="m-3" text={TEXT.binary} />
  if (lines.length === 0) return <Notice className="m-3" text={TEXT.noChanges} />
  return <FlatList testID="git-graph-diff" data={lines} keyExtractor={line => line.key} renderItem={({ item }) => <LineView line={item} onUnfold={unfold} />} />
}

export function DiffView({ client, query }: { client: Client; query: DiffQuery }) {
  const read = useRead(useCallback(async (): Promise<Read> => summarized(query.path)
    ? { kind: "summary", text: (await client.summary(query)).text }
    : { kind: "diff", diff: (await client.diff(query)).value }, [client, query]))
  const value = read?.value
  if (!value) return <Notice className="m-3" tone={read?.error ? "danger" : "info"} text={read?.error ?? TEXT.loadingDiff} />
  if (value.kind === "summary") return <ScrollView testID="git-graph-summary" contentContainerClassName="p-3">
    <Text selectable className="font-mono text-xs text-foreground">{value.text}</Text>
  </ScrollView>
  return <Lines diff={value.diff} />
}
