import { createContext, memo, useContext, useMemo, useState, type ReactNode } from "react"
import { Linking, Pressable, ScrollView, Text, View, type TextStyle } from "react-native"

import { linkable, markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { markdownImagePath, previewKind } from "@/media/model"
import { errorMessage } from "@/lib/error-message"
import { StoreContext } from "@/store"
import { MediaScopeContext, MediaView } from "~/chat/media"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { openSessionFile } from "~/workbench/open-file"
import { nativeNotifier } from "~/servers/notifier"
import { useClippedText } from "@/headless/clipped"
import { CodeBlock } from "~/markdown/code-block"
import { parseMarkdown, type Block, type Emphasis, type Inline, type ListItem } from "~/markdown/model"
import { MONO } from "~/markdown/fonts"

const BULLET = "•"
const TASK_DONE = "☑"
const TASK_OPEN = "☐"
const INLINE_CODE_SIZE = 14
const HEADING_CLASSES = ["text-2xl", "text-xl", "text-lg", "text-base", "text-base", "text-base"]
const STYLE_CLASSES: Record<Emphasis, string> = { strong: "font-semibold", emphasis: "italic", delete: "line-through" }
/** Code in running text sets its size but keeps its line's height: `text-sm` also sets a shorter line height, which
 * on Android shrinks the whole line and draws the code's background over the line above. */
const INLINE_CODE: TextStyle = { ...MONO, fontSize: INLINE_CODE_SIZE }

const SelectFootnote = createContext<(number: number | null) => void>(() => {})
const Private = createContext(false)

/** Text that does what `open` does on a tap, and says why where that fails, or plain text without `open`. */
export function LinkText({ open, children }: { open?: () => Promise<unknown>; children: ReactNode }) {
  if (!open) return children
  return <Text accessibilityRole="link" className="text-primary underline" onPress={() => void open().catch(error => nativeNotifier.error(errorMessage(error)))}>{children}</Text>
}

/** What opens a file the chat's session named in the editor, or nothing where no session is known. */
export function useFileOpener(): ((path: string, line?: number) => Promise<void>) | undefined {
  const scope = useContext(MediaScopeContext)
  const store = useContext(StoreContext)
  return store && scope ? (path, line) => openSessionFile(store, scope.session, path, line) : undefined
}

function FileLink({ node }: { node: Extract<Inline, { type: "file" }> }) {
  const openFile = useFileOpener()
  const select = useContext(SelectFootnote)
  const open = openFile && (() => {
    select(null)
    return openFile(node.path, node.line)
  })
  return <LinkText open={open}><Inlines nodes={node.children} linked /></LinkText>
}

function FootnoteRef({ number }: { number: number }) {
  const select = useContext(SelectFootnote)
  return <Text accessibilityRole="link" accessibilityLabel={`Footnote ${number}`} className="text-xs text-primary underline" onPress={() => select(number)}>{`[${number}]`}</Text>
}

function InlineNode({ node, linked }: { node: Inline; linked?: boolean }): ReactNode {
  const incognito = useContext(Private)
  switch (node.type) {
    case "text":
      return node.text
    case "code":
      return (
        <Text style={INLINE_CODE} className="bg-muted">
          {node.text}
        </Text>
      )
    case "break":
      return "\n"
    case "styled":
      return (
        <Text className={STYLE_CLASSES[node.style]}>
          <Inlines nodes={node.children} linked={linked} />
        </Text>
      )
    case "link": {
      const { href } = node
      return <LinkText open={href && !incognito ? () => Linking.openURL(href) : undefined}><Inlines nodes={node.children} linked={!!href} /></LinkText>
    }
    case "file": return <FileLink node={node} />
    case "footnote": return <FootnoteRef number={node.number} />
    case "image": {
      if (incognito) return node.alt
      const href = linkable(node.src)
      return href ? <LinkText open={linked ? undefined : () => Linking.openURL(href)}>{`Remote image: ${node.alt || href}`}</LinkText> : node.alt
    }
  }
}

function Inlines({ nodes, linked }: { nodes: Inline[]; linked?: boolean }) {
  return nodes.map((node, index) => <InlineNode key={index} node={node} linked={linked} />)
}

type Run = Inline[] | { path: string; title: string }

/** Native text cannot size a thumbnail. Lift images out of text, including emphasis around them. */
function runs(nodes: Inline[], cwd: string | null): Run[] {
  const result: Run[] = []
  const add = (node: Inline) => {
    const last = result.at(-1)
    if (Array.isArray(last)) last.push(node)
    else result.push([node])
  }
  for (const node of nodes) {
    if (node.type === "image") {
      const path = markdownImagePath(node.src, cwd)
      if (path && previewKind({ filename: path }) === "image") {
        result.push({ path, title: node.alt || path.split("/").at(-1)! })
        continue
      }
    } else if ("children" in node) {
      for (const child of runs(node.children, cwd)) {
        if (Array.isArray(child)) add({ ...node, children: child })
        else result.push(child)
      }
      continue
    }
    add(node)
  }
  return result
}

function Paragraph({ nodes, className = "text-base" }: { nodes: Inline[]; className?: string }) {
  const scope = useContext(MediaScopeContext)
  const flow = scope ? runs(nodes, scope.cwd ?? null) : [nodes]
  return flow.map((run, index) => Array.isArray(run) ? (
    <Text key={index} selectable className={`text-foreground ${className}`}><Inlines nodes={run} /></Text>
  ) : <MediaView key={`${index}:${run.path}`} item={{ kind: "image", title: run.title, source: { type: "file", path: run.path } }} />)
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
  const incognito = useContext(Private)
  switch (block.type) {
    case "paragraph":
      return <Paragraph nodes={block.children} />
    case "heading":
      return <Paragraph nodes={block.children} className={`font-semibold ${HEADING_CLASSES[block.depth - 1]}`} />
    case "code":
      return <CodeBlock text={block.text} language={incognito ? null : block.language} />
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
    case "definition":
      return <View className="flex-row gap-2 border-t border-border pt-1"><Text className="text-sm text-muted-foreground">{block.number}.</Text><View className="min-w-0 flex-1"><Blocks blocks={block.children} /></View></View>
  }
}

function Blocks({ blocks }: { blocks: Block[] }) {
  return blocks.map((block, index) => <BlockNode key={index} block={block} />)
}

/** One part of a message, parsed again only when its own text changes. */
const Part = memo(function Part({ text }: { text: string }) {
  const parsed = useMemo(() => parseMarkdown(text), [text])
  const [number, setNumber] = useState<number | null>(null)
  const note = number === null ? null : parsed.find(block => block.type === "definition" && block.number === number)
  return <SelectFootnote value={setNumber}>
    <Blocks blocks={parsed} />
    {note?.type === "definition" && <BottomSheet visible testID="footnote" header={<SheetTitle>Footnote {number}</SheetTitle>} onClose={() => setNumber(null)}>
      <Blocks blocks={note.children} />
    </BottomSheet>}
  </SelectFootnote>
})

/** Agent-written Markdown, a page at a time. While it streams, text that a
 * later chunk may still turn into markup waits, and only the part still
 * growing parses again. */
export function Markdown({ text, streaming = false, incognito = false }: { text: string; streaming?: boolean; incognito?: boolean }) {
  const { shown, more, showMore } = useClippedText(text)
  const source = streaming ? streamingText(shown) : shown
  const parts = wholeDocument(source) ? [source] : markdownBlocks(source)
  return (
    <View className="gap-2">
      <Private value={incognito}>
        {parts.map((part, index) => (
          <Part key={index} text={part} />
        ))}
      </Private>
      {more !== null && (
        <Pressable accessibilityRole="button" onPress={showMore} className="min-h-11 justify-center self-start">
          <Text className="text-sm text-primary">{more}</Text>
        </Pressable>
      )}
    </View>
  )
}
