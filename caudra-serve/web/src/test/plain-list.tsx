import { mock } from "bun:test"
import { memo, Profiler, useImperativeHandle, useRef, type ReactNode, type Ref } from "react"

interface PlainListProps<Row> {
  data: readonly Row[]
  renderItem: (info: { item: Row; index: number }) => ReactNode
  keyExtractor: (item: Row, index: number) => string
  ref?: Ref<unknown>
  className?: string
  [prop: string]: unknown
}

/** What the list under test did: where it was told to scroll ("end", or a row
 * index), what it was last given, how often it drew, and how often React
 * committed work inside each row, by row key. */
export const shownList: { scrolls: (number | "end")[]; props: Record<string, unknown>; renders: number; commits: Record<string, number> } = {
  scrolls: [],
  props: {},
  renders: 0,
  commits: {},
}

const SHOWN_PROP = /^(data-|aria-|role$)/

function committed(key: string) {
  shownList.commits[key] = (shownList.commits[key] ?? 0) + 1
}

interface PlainRowProps<Row> {
  id: string
  item: Row
  index: number
  renderItem: PlainListProps<Row>["renderItem"]
}

/** One row, drawn again only when its item, its place, or how rows are drawn changes, as the virtual list does. */
const PlainRow = memo(function PlainRow<Row>({ id, item, index, renderItem }: PlainRowProps<Row>) {
  return (
    <Profiler id={id} onRender={committed}>
      {renderItem({ item, index })}
    </Profiler>
  )
}) as <Row>(props: PlainRowProps<Row>) => ReactNode

/** Stands in for the virtual list, which draws no row where nothing is laid
 * out: every row is drawn, and a scroll is only recorded. */
function PlainList<Row>({ data, renderItem, keyExtractor, ref, className, ListHeaderComponent, ListFooterComponent, ...props }: PlainListProps<Row>) {
  const node = useRef<HTMLDivElement>(null)
  shownList.props = props
  shownList.renders++
  useImperativeHandle(ref, () => ({
    scrollToEnd: async () => void shownList.scrolls.push("end"),
    scrollToIndex: async ({ index }: { index: number }) => void shownList.scrolls.push(index),
    getScrollableNode: () => node.current,
  }))
  const shown = Object.fromEntries(Object.entries(props).filter(([name]) => SHOWN_PROP.test(name)))
  return (
    <div ref={node} className={className} {...shown}>
      {ListHeaderComponent as ReactNode}
      {data.map((item, index) => {
        const key = keyExtractor(item, index)
        return <PlainRow key={key} id={key} item={item} index={index} renderItem={renderItem} />
      })}
      {ListFooterComponent as ReactNode}
    </div>
  )
}

void mock.module("@legendapp/list/react", () => ({ LegendList: PlainList }))
