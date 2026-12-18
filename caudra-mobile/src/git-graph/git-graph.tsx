import { useCallback, useEffect, useImperativeHandle, useMemo, useRef, useState, type Ref } from "react"
import { ActivityIndicator, FlatList, ScrollView, Text, TextInput, View } from "react-native"
import { useCSSVariable } from "uniwind"

import type { NodeId } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { workbenchClient } from "@/workbench/client"
import type { DiffQuery } from "@/workbench/schema"
import type { ServerConnection } from "~/servers/connection"
import { Button } from "~/ui/button"
import { ChoiceChips } from "~/ui/choice-chips"
import { EmptyState } from "~/ui/empty-state"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { CommitView, RangeView, ScreenHeader, type ChangedFile } from "./commit-view"
import { DiffView } from "./diff-view"
import { GraphRowView, type PaintColor } from "./graph-row"
import { lanesWidth, PAINT_VARIABLES, paintVariable, ROW_HEIGHT } from "./lanes"
import {
  fileQuery, itemKey, markerLabel, markerRange, matchBeyond, searchMatches, shortHash, SOURCES, TEXT,
  type GraphItem, type Range, type SourceKind,
} from "./model"
import { useGraphPages } from "./use-graph"

export type GitGraphHandle = { back: () => boolean }

type Screen =
  | { kind: "commit"; id: string }
  | { kind: "range"; title: string; range: Range }
  | { kind: "diff"; title: string; query: DiffQuery }

type Props = {
  connection: Pick<ServerConnection, "request">
  tree: Worktree
  node: NodeId
  onClose: () => void
  ref?: Ref<GitGraphHandle>
}

const MAX_SHOWN_LANES = 8
const MAX_SEEK_PAGES = 20
const END_THRESHOLD = 0.5
const NO_TOKEN = () => null

function useLaneColors(): PaintColor {
  const key = JSON.stringify(useCSSVariable(PAINT_VARIABLES).map(value => value === undefined ? null : String(value)))
  return useMemo(() => {
    const values: (string | null)[] = JSON.parse(key)
    const colors = new Map(PAINT_VARIABLES.map((name, index) => [name, values[index] ?? undefined]))
    return paint => colors.get(paintVariable(paint))
  }, [key])
}

function searchCount({ query, matches, current, seeking, complete }: { query: string; matches: number[]; current: number | null; seeking: boolean; complete: boolean }): string {
  if (seeking) return TEXT.seeking
  if (!query.trim()) return ""
  if (matches.length === 0) return TEXT.noMatch
  const position = current === null ? 0 : matches.indexOf(current) + 1
  return `${position}/${matches.length}${complete ? "" : "+"}`
}

function screenTitle(screen: Screen): string {
  return screen.kind === "commit" ? shortHash(screen.id) : screen.title
}

export function GitGraph({ connection, tree, node, onClose, ref }: Props) {
  const client = useMemo(() => workbenchClient(tree.id, { node, token: NO_TOKEN, fetch: connection.request }), [connection, node, tree.id])
  const [source, setSource] = useState<SourceKind>("auto")
  const graph = useGraphPages(client, source)
  const [stack, setStack] = useState<Screen[]>([])
  const top = stack.at(-1)
  const open = useCallback((screen: Screen) => setStack(previous => [...previous, screen]), [])
  const back = useCallback(() => setStack(previous => previous.slice(0, -1)), [])
  useImperativeHandle(ref, () => ({ back: () => { if (stack.length === 0) return false; back(); return true } }), [stack.length, back])

  const { head, upstream } = graph
  const openItem = useCallback((item: GraphItem) => {
    if (item.commit) return open({ kind: "commit", id: item.commit.id })
    const range = markerRange(item.row.kind, { head, upstream })
    if (range) open({ kind: "range", title: markerLabel(item.row.kind, upstream?.name ?? null), range })
  }, [open, head, upstream])

  const openFile = (changes: { commit: string } | Range) => (file: ChangedFile) =>
    open({ kind: "diff", title: file.path, query: fileQuery(file, changes) })

  return <View testID="git-graph" className="flex-1 bg-background">
    <View className={top ? "hidden" : "flex-1"}>
      <GraphList graph={graph} tree={tree} source={source} onSource={setSource} onOpen={openItem} onClose={onClose} />
    </View>
    {top && <View className="flex-1">
      <ScreenHeader title={screenTitle(top)} onBack={back}>
        <IconButton icon={icons.close} label={TEXT.close} onPress={onClose} />
      </ScreenHeader>
      {top.kind === "commit" && <CommitView key={top.id} client={client} id={top.id} onOpenFile={openFile({ commit: top.id })} onOpenCommit={id => open({ kind: "commit", id })} />}
      {top.kind === "range" && <RangeView client={client} base={top.range.base} revision={top.range.revision} onOpenFile={openFile(top.range)} />}
      {top.kind === "diff" && <DiffView client={client} query={top.query} />}
    </View>}
  </View>
}

type ListProps = {
  graph: ReturnType<typeof useGraphPages>
  tree: Worktree
  source: SourceKind
  onSource: (source: SourceKind) => void
  onOpen: (item: GraphItem) => void
  onClose: () => void
}

function GraphList({ graph, tree, source, onSource, onOpen, onClose }: ListProps) {
  const list = useRef<FlatList<GraphItem>>(null)
  const color = useLaneColors()
  const [searching, setSearching] = useState(false)
  const [query, setQuery] = useState("")
  const [current, setCurrent] = useState<number | null>(null)
  const [seek, setSeek] = useState<number | null>(null)
  const matches = useMemo(() => searchMatches(graph.items, query), [graph.items, query])
  const width = lanesWidth(Math.min(Math.max(graph.lanes, 1), MAX_SHOWN_LANES))
  const upstream = graph.upstream?.name ?? null
  const { more } = graph

  const show = useCallback((index: number) => {
    setCurrent(index)
    list.current?.scrollToIndex({ index, viewPosition: 0.5, animated: true })
  }, [])

  function step(direction: 1 | -1) {
    const found = matchBeyond(matches, current, direction)
    if (found !== null) return show(found)
    if (direction === 1 && graph.next !== null) return setSeek(0)
    const wrapped = matchBeyond(matches, null, direction)
    if (wrapped !== null) show(wrapped)
  }

  useEffect(() => {
    if (seek === null || graph.loading) return
    const found = matchBeyond(matches, current, 1)
    if (found !== null) {
      setSeek(null)
      show(found)
    } else if (graph.next === null || graph.error !== null || seek >= MAX_SEEK_PAGES) {
      setSeek(null)
      const wrapped = matchBeyond(matches, null, 1)
      if (wrapped !== null) show(wrapped)
    } else {
      setSeek(seek + 1)
      more()
    }
  }, [seek, graph.loading, graph.next, graph.error, matches, current, show, more])

  function changeQuery(text: string) {
    setQuery(text)
    setCurrent(null)
    setSeek(null)
  }

  function closeSearch() {
    setSearching(false)
    changeQuery("")
  }

  function restart(reload: () => void) {
    setCurrent(null)
    setSeek(null)
    reload()
  }

  const matched = current === null ? null : graph.items[current]

  return <View className="flex-1">
    <View className="flex-row items-center gap-1 border-b border-border pl-3 pr-1">
      <View className="min-w-0 flex-1">
        <Text accessibilityRole="header" className="text-base font-semibold text-foreground">{TEXT.title}</Text>
        <Text numberOfLines={1} className="text-xs text-muted-foreground">{tree.branch ?? tree.root}</Text>
      </View>
      <IconButton icon={icons.search} label={TEXT.search} selected={searching} onPress={() => searching ? closeSearch() : setSearching(true)} testID="git-graph-search-toggle" />
      <IconButton icon={icons.refresh} label={TEXT.refresh} onPress={() => restart(graph.reload)} disabled={graph.loading} />
      <IconButton icon={icons.close} label={TEXT.close} onPress={onClose} testID="git-graph-close" />
    </View>
    {searching && <View className="flex-row items-center gap-1 border-b border-border pl-3 pr-1">
      <TextInput testID="git-graph-search" autoFocus accessibilityLabel={TEXT.search} placeholder={TEXT.searchPlaceholder} placeholderTextColorClassName="accent-muted-foreground"
        value={query} onChangeText={changeQuery} onSubmitEditing={() => step(1)} submitBehavior="submit" returnKeyType="search"
        autoCorrect={false} autoCapitalize="none" className="min-h-[44px] min-w-0 flex-1 text-base text-foreground" />
      <Text accessibilityLiveRegion="polite" testID="git-graph-search-count" className="text-xs text-muted-foreground">
        {searchCount({ query, matches, current, seeking: seek !== null, complete: graph.next === null })}
      </Text>
      <IconButton icon={icons.up} size="sm" label={TEXT.previousMatch} onPress={() => step(-1)} disabled={!query.trim() || seek !== null} />
      <IconButton icon={icons.down} size="sm" label={TEXT.nextMatch} onPress={() => step(1)} disabled={!query.trim() || seek !== null} testID="git-graph-next-match" />
    </View>}
    <ScrollView horizontal showsHorizontalScrollIndicator={false} className="grow-0" contentContainerClassName="px-3 py-2">
      <ChoiceChips label={TEXT.source} options={SOURCES} chosen={source} onChoose={next => restart(() => onSource(next))} testID="git-graph-source" />
    </ScrollView>
    {graph.items.length === 0
      ? <GraphState graph={graph} />
      : <FlatList
        ref={list}
        testID="git-graph-list"
        data={graph.items}
        keyExtractor={itemKey}
        extraData={matched}
        getItemLayout={(_, index) => ({ length: ROW_HEIGHT, offset: ROW_HEIGHT * index, index })}
        renderItem={({ item }) => <GraphRowView item={item} width={width} color={color} upstream={upstream} matched={item === matched} onPress={onOpen} />}
        onEndReached={more}
        onEndReachedThreshold={END_THRESHOLD}
        ListFooterComponent={<GraphFooter graph={graph} />}
      />}
  </View>
}

function GraphState({ graph }: { graph: ListProps["graph"] }) {
  if (graph.error !== null) return <Notice className="m-3" tone="danger" text={graph.error} action={<Button label={TEXT.refresh} onPress={graph.reload} />} />
  if (graph.loading) return <View className="flex-row items-center justify-center gap-2 p-6">
    <ActivityIndicator />
    <Text className="text-sm text-muted-foreground">{TEXT.loading}</Text>
  </View>
  return <EmptyState icon={icons.changes} text={TEXT.noCommits} />
}

function GraphFooter({ graph }: { graph: ListProps["graph"] }) {
  if (graph.error !== null) return <Notice className="m-3" tone="danger" text={graph.error} action={<Button label={TEXT.retry} onPress={graph.more} />} />
  if (graph.loading) return <View className="flex-row items-center justify-center gap-2 p-4">
    <ActivityIndicator />
    <Text className="text-sm text-muted-foreground">{TEXT.loadingMore}</Text>
  </View>
  if (graph.next !== null) return null
  return <Text className="p-4 text-center text-xs text-muted-foreground">{graph.shallow ? TEXT.shallow : TEXT.start}</Text>
}
