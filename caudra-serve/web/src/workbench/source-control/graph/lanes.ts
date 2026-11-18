import type { GitGraph } from "@/workbench/schema"

export type GraphRow = GitGraph["layout"]["rows"][number]
export type LaneColor = GraphRow["color"]
export type Lane = GraphRow["input"][number]
/** A lane's colour, or the background that rings a node so lines behind it stop short. */
export type Paint = LaneColor | "background"
export type GraphPath = { d: string; color: LaneColor; dashed?: boolean }
export type GraphCircle = { r: number; fill: Paint; stroke?: Paint; strokeWidth?: number; dashed?: boolean }
export type RowGraph = { width: number; cx: number; paths: GraphPath[]; circles: GraphCircle[] }

export const LANE_WIDTH = 11
export const ROW_HEIGHT = 22
const MIDDLE = ROW_HEIGHT / 2
const CURVE_RADIUS = 5
const CIRCLE_RADIUS = 4
const RING_WIDTH = 2
const PALETTE_VARIABLES = 10

const x = (lane: number) => LANE_WIDTH * (lane + 1)
const vertical = (lane: number, from: number, to: number) => `M ${x(lane)} ${from} V ${to}`

/** The lines and node of one graph row, after VS Code's swimlanes. A lane
 * that keeps its index runs straight down. One whose index drops, as a lane
 * to its left ended, shifts left over two arcs. A lane that ends at this
 * commit curves into the node, and each parent past the first leaves the node
 * for a new lane on the right. `parents` is the commit's parent count, unused
 * on an incoming or outgoing row, which sits on a lane that passes through.
 * A `boundary` commit's parents were never cloned, so its lane ends in a
 * dashed stub. A lane only remote-tracking branches reach is dashed, and a
 * `remoteOnly` commit's node is hollow. */
export function rowGraph(row: GraphRow, commitParents: number, boundary = false, remoteOnly = false): RowGraph {
  const { id, column, input, output } = row
  const parents = boundary ? 0 : commitParents
  const paths: GraphPath[] = []
  const draw = (d: string, lane: Pick<Lane, "color" | "remote_only">) => paths.push(lanePath(d, lane))
  let next = 0
  for (const [index, lane] of input.entries()) {
    if (id !== null && lane.id === id) {
      if (index === column) { if (parents > 0) next++ }
      else draw(`M ${x(index)} 0 A ${LANE_WIDTH} ${LANE_WIDTH} 0 0 1 ${x(index - 1)} ${MIDDLE} H ${x(column)}`, lane)
      continue
    }
    if (next === index) draw(vertical(index, 0, ROW_HEIGHT), lane)
    else draw([
      `M ${x(index)} 0 V ${MIDDLE - CURVE_RADIUS}`,
      `A ${CURVE_RADIUS} ${CURVE_RADIUS} 0 0 1 ${x(index) - CURVE_RADIUS} ${MIDDLE}`,
      `H ${x(next) + CURVE_RADIUS}`,
      `A ${CURVE_RADIUS} ${CURVE_RADIUS} 0 0 0 ${x(next)} ${MIDDLE + CURVE_RADIUS}`,
      `V ${ROW_HEIGHT}`,
    ].join(" "), lane)
    next++
  }
  const extra = id === null ? 0 : Math.max(0, parents - 1)
  for (let lane = output.length - extra; lane < output.length; lane++) {
    draw(`M ${x(lane - 1)} ${MIDDLE} A ${LANE_WIDTH} ${LANE_WIDTH} 0 0 1 ${x(lane)} ${ROW_HEIGHT} M ${x(lane - 1)} ${MIDDLE} H ${x(column)}`, output[lane]!)
  }
  if (id !== null && input[column]?.id === id) draw(vertical(column, 0, MIDDLE), input[column]!)
  if (id === null ? column >= input.length : parents > 0) draw(vertical(column, MIDDLE, ROW_HEIGHT), { color: row.color, remote_only: output[column]?.remote_only })
  if (boundary) paths.push({ d: vertical(column, MIDDLE, ROW_HEIGHT), color: row.color, dashed: true })
  return { width: LANE_WIDTH * (Math.max(input.length, output.length, column + 1) + 1), cx: x(column), paths, circles: circles(row, remoteOnly) }
}

const lanePath = (d: string, { color, remote_only }: Pick<Lane, "color" | "remote_only">): GraphPath =>
  remote_only ? { d, color, dashed: true } : { d, color }

function circles({ kind, color }: GraphRow, remoteOnly: boolean): GraphCircle[] {
  const hollow: GraphCircle = { r: CIRCLE_RADIUS, fill: "background", stroke: color, strokeWidth: 1 }
  if (remoteOnly && (kind === "node" || kind === "merge")) return [hollow]
  switch (kind) {
    case "head": return [{ r: CIRCLE_RADIUS + 2, fill: color, stroke: "background", strokeWidth: RING_WIDTH }, { r: RING_WIDTH, fill: "background" }]
    case "merge": return [{ r: CIRCLE_RADIUS + 1, fill: "background", stroke: color, strokeWidth: RING_WIDTH }, { r: RING_WIDTH, fill: color }]
    case "incoming":
    case "outgoing": return [{ r: CIRCLE_RADIUS + 1, fill: "background", stroke: color, strokeWidth: 1, dashed: true }]
    case "node": return [{ r: CIRCLE_RADIUS, fill: color, stroke: "background", strokeWidth: RING_WIDTH }]
  }
}

/** Straight lines down the lanes, for rows that sit below a commit, such as its files. */
export function laneLines(lanes: readonly Lane[]): GraphPath[] {
  return lanes.map((lane, index) => lanePath(vertical(index, 0, ROW_HEIGHT), lane))
}

export function paint(color: Paint): string {
  if (color === "background") return "var(--graph-halo, var(--background))"
  return typeof color === "string" ? `var(--graph-${color})` : `var(--graph-${color.palette % PALETTE_VARIABLES + 1})`
}
