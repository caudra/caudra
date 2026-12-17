import { useCallback, type ReactNode } from "react"
import { Pressable, ScrollView, Text, View } from "react-native"

import { relativeTime } from "@/apps/text"
import type { workbenchClient } from "@/workbench/client"
import type { RangeFiles } from "@/workbench/schema"
import { useRead } from "~/receipt/read"
import { copyText } from "~/ui/clipboard"
import { DetailRow } from "~/ui/detail-row"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { RefChip } from "./graph-row"
import { SECOND_MS, shortHash, shownFiles, shownRefs, STATUS_WORDS, TEXT, type FileStatus } from "./model"

type Client = ReturnType<typeof workbenchClient>
export type ChangedFile = RangeFiles["files"][number]

const STATUS_CLASSES: Record<FileStatus, string> = {
  M: "text-amber-700 dark:text-amber-400",
  A: "text-emerald-700 dark:text-emerald-400",
  D: "text-destructive",
  R: "text-sky-700 dark:text-sky-400",
  U: "text-destructive",
  "!": "text-muted-foreground",
}

export function ScreenHeader({ title, onBack, children }: { title: string; onBack: () => void; children?: ReactNode }) {
  return <View className="flex-row items-center gap-1 border-b border-border px-1">
    <IconButton icon={icons.previous} label={TEXT.back} onPress={onBack} testID="git-graph-back" />
    <Text numberOfLines={1} accessibilityRole="header" className="min-w-0 flex-1 text-base font-semibold text-foreground">{title}</Text>
    {children}
  </View>
}

function FileRow({ file, onOpen }: { file: ChangedFile; onOpen: (file: ChangedFile) => void }) {
  const name = file.from ? `${file.from} → ${file.path}` : file.path
  const counts = file.stats ? ` +${file.stats.additions} −${file.stats.deletions}` : ""
  return <Pressable testID={`git-graph-file-${file.path}`} accessibilityRole="button" accessibilityLabel={`${name}, ${STATUS_WORDS[file.status]}${counts}`}
    onPress={() => onOpen(file)} className="min-h-11 flex-row items-center gap-2 px-3 py-1 active:bg-accent">
    <Text className={`w-4 font-mono text-sm font-semibold ${STATUS_CLASSES[file.status]}`}>{file.status}</Text>
    <Text className="min-w-0 flex-1 text-sm text-foreground">{name}</Text>
    {file.stats && <Text className="font-mono text-xs text-muted-foreground">{counts.trim()}</Text>}
  </Pressable>
}

export function FileList({ changes, onOpen }: { changes: RangeFiles; onOpen: (file: ChangedFile) => void }) {
  return <View>
    <Text accessibilityRole="header" className="px-3 pb-1 pt-3 text-xs font-semibold uppercase text-muted-foreground">{`${TEXT.files} (${changes.total})`}</Text>
    {changes.files.length === 0 && <Notice className="mx-3" text={TEXT.noFiles} />}
    {changes.files.map(file => <FileRow key={file.path} file={file} onOpen={onOpen} />)}
    {changes.truncated && <Notice className="mx-3" tone="warning" text={shownFiles(changes.files.length, changes.total)} />}
  </View>
}

export function CommitView({ client, id, onOpenFile, onOpenCommit }: {
  client: Client
  id: string
  onOpenFile: (file: ChangedFile) => void
  onOpenCommit: (id: string) => void
}) {
  const read = useRead(useCallback(() => client.commitDetail(id), [client, id]))
  const detail = read?.value
  if (!detail) return <Notice className="m-3" tone={read?.error ? "danger" : "info"} text={read?.error ?? TEXT.loadingCommit} />
  const date = new Date(detail.committed * SECOND_MS)
  return <ScrollView testID="git-graph-commit" contentContainerClassName="pb-6">
    <View className="gap-2 p-3">
      <Text selectable className="text-base font-semibold text-foreground">{detail.summary}</Text>
      {detail.refs.length > 0 && <View className="flex-row flex-wrap gap-1">
        {shownRefs(detail.refs).map(ref => <RefChip key={`${ref.kind}:${ref.name}`} gitRef={ref} />)}
      </View>}
      {detail.body && <Text selectable className="text-sm text-foreground">{detail.body}</Text>}
      <View className="flex-row items-center justify-between gap-3">
        <Text className="text-sm text-muted-foreground">{TEXT.commit}</Text>
        <View className="shrink flex-row items-center">
          <Text selectable className="shrink font-mono text-sm text-foreground">{shortHash(detail.id)}</Text>
          <IconButton icon={icons.copy} size="sm" label={TEXT.copyHash} onPress={() => void copyText(detail.id)} />
        </View>
      </View>
      <DetailRow label={TEXT.author} value={`${detail.author} <${detail.email}>`} />
      <DetailRow label={TEXT.date} value={`${date.toLocaleString()} (${relativeTime(date.getTime())})`} />
      {detail.parents.length > 0 && <View className="flex-row flex-wrap items-center justify-between gap-x-3">
        <Text className="text-sm text-muted-foreground">{TEXT.parents}</Text>
        <View className="flex-row flex-wrap">
          {detail.boundary
            ? <Text className="text-sm text-muted-foreground">{`${detail.parents.map(shortHash).join(", ")} (${TEXT.notCloned})`}</Text>
            : detail.parents.map(parent => <Pressable key={parent} accessibilityRole="link" accessibilityLabel={`${TEXT.parents} ${shortHash(parent)}`}
              onPress={() => onOpenCommit(parent)} className="min-h-11 justify-center px-2 active:bg-accent">
              <Text className="font-mono text-sm text-primary">{shortHash(parent)}</Text>
            </Pressable>)}
        </View>
      </View>}
    </View>
    <FileList changes={detail} onOpen={onOpenFile} />
  </ScrollView>
}

export function RangeView({ client, base, revision, onOpenFile }: { client: Client; base: string; revision: string; onOpenFile: (file: ChangedFile) => void }) {
  const read = useRead(useCallback(() => client.range(base, revision), [client, base, revision]))
  if (!read?.value) return <Notice className="m-3" tone={read?.error ? "danger" : "info"} text={read?.error ?? TEXT.loadingFiles} />
  return <ScrollView testID="git-graph-range" contentContainerClassName="pb-6">
    <Text selectable className="px-3 pt-3 font-mono text-xs text-muted-foreground">{`${shortHash(base)}..${shortHash(revision)}`}</Text>
    <FileList changes={read.value} onOpen={onOpenFile} />
  </ScrollView>
}
