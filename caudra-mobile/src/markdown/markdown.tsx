import { memo, useMemo, type ReactNode } from "react"
import { Linking, Pressable, ScrollView, Text, View } from "react-native"

import { markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { useClippedText } from "@/headless/clipped"
import { parseMarkdown, type Block, type Emphasis, type Inline, type ListItem } from "~/markdown/model"
import { MONO } from "~/markdown/fonts"

const BULLET = "•"
const TASK_DONE = "☑"
const TASK_OPEN = "☐"
const HEADING_CLASSES = ["text-2xl", "text-xl", "text-lg", "text-base", "text-base", "text-base"]
const STYLE_CLASSES: Record<Emphasis, string> = { strong: "font-semibold", emphasis: "italic", delete: "line-through" }

function InlineNode({ node }: { node: Inline }): ReactNode {
  switch (node.type) {
    case "text":
      return node.text
    case "code":
      return (
        <Text style={MONO} className="bg-muted text-sm">
          {node.text}
        </Text>
      )
    case "break":
      return "\n"
    case "styled":
      return (
        <Text className={STYLE_CLASSES[node.style]}>
          <Inlines nodes={node.children} />
        </Text>
      )
    case "link": {
      const { href } = node
      if (href === null) return <Inlines nodes={node.children} />
      return (
        <Text className="text-primary underline" onPress={() => void Linking.openURL(href)}>
          <Inlines nodes={node.children} />
        </Text>
      )
    }
  }
}

function Inlines({ nodes }: { nodes: Inline[] }) {
  return nodes.map((node, index) => <InlineNode key={index} node={node} />)
}

function Paragraph({ nodes, className = "text-base" }: { nodes: Inline[]; className?: string }) {
  return (
    <Text selectable className={`text-foreground ${className}`}>
      <Inlines nodes={nodes} />
    </Text>
  )
}

/** A code block that keeps its lines and scrolls sideways. */
export function CodeBlock({ text }: { text: string }) {
  return (
    <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="p-2">
      <Text selectable style={MONO} className="text-sm text-foreground">
        {text}
      </Text>
    </ScrollView>
  )
}

function ItemMark({ ordered, number, checked }: { ordered: boolean; number: number; checked: boolean | null }) {
  const mark = checked === null ? (ordered ? `${number}.` : BULLET) : checked ? TASK_DONE : TASK_OPEN
  return <Text className="min-w-5 text-base text-muted-foreground">{mark}</Text>
}

function List({ ordered, start, items }: { ordered: boolean; start: number; items: ListItem[] }) {
  return (
    <View className="gap-1">
      {items.map((item, index) => (
        <View key={index} className="flex-row gap-2">
          <ItemMark ordered={ordered} number={start + index} checked={item.checked} />
          <View className="min-w-0 flex-1 gap-1">
            <Blocks blocks={item.children} />
          </View>
        </View>
      ))}
    </View>
  )
}

function Table({ header, rows }: { header: Inline[][]; rows: Inline[][][] }) {
  return (
    <ScrollView horizontal>
      <View className="rounded-md border border-border">
        {[header, ...rows].map((cells, rowIndex) => (
          <View key={rowIndex} className={`flex-row ${rowIndex === 0 ? "bg-muted" : "border-t border-border"}`}>
            {cells.map((cell, cellIndex) => (
              <View key={cellIndex} className="w-36 px-2 py-1">
                <Paragraph nodes={cell} className={rowIndex === 0 ? "text-sm font-semibold" : "text-sm"} />
              </View>
            ))}
          </View>
        ))}
      </View>
    </ScrollView>
  )
}

function BlockNode({ block }: { block: Block }) {
  switch (block.type) {
    case "paragraph":
      return <Paragraph nodes={block.children} />
    case "heading":
      return <Paragraph nodes={block.children} className={`font-semibold ${HEADING_CLASSES[block.depth - 1]}`} />
    case "code":
      return <CodeBlock text={block.text} />
    case "list":
      return <List ordered={block.ordered} start={block.start} items={block.items} />
    case "quote":
      return (
        <View className="gap-2 border-l-2 border-border pl-3">
          <Blocks blocks={block.children} />
        </View>
      )
    case "table":
      return <Table header={block.header} rows={block.rows} />
    case "rule":
      return <View className="h-px bg-border" />
  }
}

function Blocks({ blocks }: { blocks: Block[] }) {
  return blocks.map((block, index) => <BlockNode key={index} block={block} />)
}

/** One part of a message, parsed again only when its own text changes. */
const Part = memo(function Part({ text }: { text: string }) {
  const parsed = useMemo(() => parseMarkdown(text), [text])
  return <Blocks blocks={parsed} />
})

/** Agent-written Markdown, a page at a time. While it streams, text that a
 * later chunk may still turn into markup waits, and only the part still
 * growing parses again. */
export function Markdown({ text, streaming = false }: { text: string; streaming?: boolean }) {
  const { shown, more, showMore } = useClippedText(text)
  const source = streaming ? streamingText(shown) : shown
  const parts = wholeDocument(source) ? [source] : markdownBlocks(source)
  return (
    <View className="gap-2">
      {parts.map((part, index) => (
        <Part key={index} text={part} />
      ))}
      {more !== null && (
        <Pressable onPress={showMore}>
          <Text className="text-sm text-primary">{more}</Text>
        </Pressable>
      )}
    </View>
  )
}
