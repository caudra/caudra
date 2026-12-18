import { memo } from "react"
import { Pressable, Text, View } from "react-native"
import Svg, { Circle, Path } from "react-native-svg"

import { relativeTime } from "@/apps/text"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { paintVariable, ROW_HEIGHT, rowGraph, type Paint, type RowGraph } from "./lanes"
import { itemKey, markerLabel, SECOND_MS, shortHash, shownRefs, TEXT, type GraphItem, type GraphRef } from "./model"

export type PaintColor = (paint: Paint) => string | undefined

const LINE_WIDTH = 2
const DASH = "3 3"
const MAX_ROW_REFS = 2
const REF_CLASSES: Record<GraphRef["kind"], string> = {
  head: "border-primary bg-primary text-primary-foreground",
  branch: "border-border text-foreground",
  remote: "border-dashed border-border text-muted-foreground",
  tag: "border-border bg-muted text-muted-foreground",
}

const LANE_BORDERS: Record<string, string> = {
  "--graph-current": "border-(--graph-current)",
  "--graph-remote": "border-(--graph-remote)",
  "--graph-base": "border-(--graph-base)",
  "--graph-1": "border-(--graph-1)",
  "--graph-2": "border-(--graph-2)",
  "--graph-3": "border-(--graph-3)",
  "--graph-4": "border-(--graph-4)",
  "--graph-5": "border-(--graph-5)",
  "--graph-6": "border-(--graph-6)",
  "--graph-7": "border-(--graph-7)",
  "--graph-8": "border-(--graph-8)",
  "--graph-9": "border-(--graph-9)",
  "--graph-10": "border-(--graph-10)",
}

const graphs = new WeakMap<GraphItem, RowGraph>()

function itemGraph(item: GraphItem): RowGraph {
  let graph = graphs.get(item)
  if (!graph) graphs.set(item, graph = rowGraph(item.row, item.commit?.parents.length ?? 0, item.commit?.boundary, item.commit?.remote_only))
  return graph
}

export function RefChip({ gitRef, lane }: { gitRef: GraphRef; lane?: Paint }) {
  const border = gitRef.kind === "head" || lane === undefined ? "" : LANE_BORDERS[paintVariable(lane)]
  return <Text numberOfLines={1} className={`max-w-40 rounded border px-1.5 text-xs ${REF_CLASSES[gitRef.kind]} ${border}`}>{gitRef.name}</Text>
}

function Lanes({ item, width, color }: { item: GraphItem; width: number; color: PaintColor }) {
  const { cx, paths, circles } = itemGraph(item)
  return <View className="overflow-hidden" style={{ width, height: ROW_HEIGHT }}>
    <Svg width={width} height={ROW_HEIGHT}>
      {paths.map((path, index) => <Path key={index} d={path.d} fill="none" stroke={color(path.color)} strokeWidth={LINE_WIDTH} strokeDasharray={path.dashed ? DASH : undefined} />)}
      {circles.map((circle, index) => <Circle key={`node-${index}`} cx={cx} cy={ROW_HEIGHT / 2} r={circle.r} fill={color(circle.fill)}
        stroke={circle.stroke && color(circle.stroke)} strokeWidth={circle.strokeWidth} strokeDasharray={circle.dashed ? DASH : undefined} />)}
    </Svg>
  </View>
}

type RowProps = { item: GraphItem; width: number; color: PaintColor; upstream: string | null; matched: boolean; onPress: (item: GraphItem) => void }

export const GraphRowView = memo(function GraphRowView({ item, width, color, upstream, matched, onPress }: RowProps) {
  const { commit, row } = item
  const label = commit ? commitLabel(item) : markerLabel(row.kind, upstream)
  return <Pressable testID={`git-graph-row-${itemKey(item)}`} accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ selected: matched }}
    onPress={() => onPress(item)} style={{ height: ROW_HEIGHT }} className={`flex-row items-center gap-2 pr-3 ${matched ? "bg-accent" : "active:bg-accent"}`}>
    <Lanes item={item} width={width} color={color} />
    {commit ? <CommitText item={item} /> : <View className="min-w-0 flex-1 flex-row items-center gap-1">
      <Text numberOfLines={1} className="shrink text-sm font-medium text-foreground">{label}</Text>
      <Icon icon={icons.forward} size="sm" className="text-muted-foreground" />
    </View>}
  </Pressable>
})

function CommitText({ item }: { item: GraphItem }) {
  const commit = item.commit!
  const refs = shownRefs(commit.refs)
  const hidden = refs.length - MAX_ROW_REFS
  return <View className="min-w-0 flex-1 gap-0.5">
    <View className="flex-row items-center gap-1">
      {refs.slice(0, MAX_ROW_REFS).map(ref => <RefChip key={`${ref.kind}:${ref.name}`} gitRef={ref} lane={item.row.color} />)}
      {hidden > 0 && <Text className="text-xs text-muted-foreground">{`+${hidden}`}</Text>}
      <Text numberOfLines={1} className={`shrink text-sm ${commit.remote_only ? "text-muted-foreground" : "text-foreground"}`}>{commit.summary}</Text>
    </View>
    <Text numberOfLines={1} className="text-xs text-muted-foreground">
      {`${shortHash(commit.id)} · ${commit.author} · ${relativeTime(commit.committed * SECOND_MS)}`}
    </Text>
  </View>
}

function commitLabel({ commit }: GraphItem): string {
  const { summary, refs, author, committed, remote_only } = commit!
  return [summary, ...shownRefs(refs).map(ref => ref.name), author, relativeTime(committed * SECOND_MS), ...remote_only ? [TEXT.remoteOnly] : []].join(", ")
}
