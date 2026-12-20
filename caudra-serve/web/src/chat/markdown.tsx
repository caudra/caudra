import {
  memo,
  lazy,
  Suspense,
  Children,
  createContext,
  isValidElement,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type ComponentProps,
  type ComponentType,
} from "react"
import { ImageIcon } from "lucide-react"
import ReactMarkdown, { type Components, type ExtraProps, type Options } from "react-markdown"
import remarkGfm from "remark-gfm"
import remarkMath from "remark-math"
import { CodeBlock } from "#web/chat/code-block"

import { clipText, SHOWN_CHARS } from "@/chat/budget"
import { DocsLinks, followDocsLink } from "#web/docs/links"
import { FollowOutput } from "#web/chat/follow-output"
import { mathDelimiters, remarkMathGuards } from "@/chat/math-syntax"
import { fenceClosed, linkable, markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { Streaming } from "@/chat/streaming"
import { More } from "#web/chat/show-more"
import { holdMarkdownSource, MARKDOWN_SOURCE } from "#web/chat/selection-markdown"
import { rehypeSourceSpans, SOURCE_END, SOURCE_START, sourceAttributes } from "@/chat/source-spans"
import { rehypeStreamReveal } from "@/chat/stream-reveal"
import { rehypeTaskStates } from "#web/chat/task-states"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"
import { cn } from "#web/lib/utils"
import type { NodeId } from "@/lib/node"
import { useMediaCwd, useMediaTarget } from "#web/media/context"
import { markdownImagePath, type FileSource, type RevisionSource } from "@/media/model"
import { ImageThumbnail } from "#web/media/row"
import { MediaResolver, RemoteImage, RemoteVideo } from "#web/media/remote"
import "#web/chat/streaming.css"

export { markdownBlocks } from "@/chat/markdown-blocks"

/** How often a streaming reply parsed as one document parses again: often
 * enough to read along, seldom enough that the page keeps drawing. */
export const WHOLE_PARSE_MS = 150
export const LINK_STYLE = "text-primary underline underline-offset-2"
export const REMARK_PLUGINS = [remarkGfm, remarkMath, remarkMathGuards]
const DOCUMENT_PLUGINS = [remarkGfm]
const DOCUMENT_REHYPE_PLUGINS = [rehypeTaskStates]
const Diagram = lazy(() => import("#web/chat/mermaid"))
const MathText = lazy(() => import("#web/chat/math"))
const HtmlMarkdown = lazy(() => import("#web/chat/html-markdown"))
/** How many parsed blocks `parsedBlocks` keeps. */
const MAX_PARSED_BLOCKS = 500
const MAX_PARSED_CHARS = 2 * SHOWN_CHARS
const REVEAL_BLOCKS = 2
const MAX_REVEAL_CHARS = 4096
const RUN_CHARS = 768
const PROSE_START = /^\p{L}/u
const PROSE_WORD = /^(?:[\p{L}\p{N}.,!?'’();-]+|(?:\*\*[\p{L}\p{N}-]+\*\*|`[^`\s\0]+`)[.,!?;]*)$/u

/** Blocks of settled chat Markdown as they parsed, by `blockKey`, the
 * latest drawn last, so a row drawn again once a list recycled it, or its
 * tab showed again, skips the parse. */
const parsedBlocks = new Map<string, ReactNode>()
let parsedChars = 0

/** What a block parses from. The footnote prefix counts only where the
 * block may hold a footnote, the one place it shows. */
const blockKey = (text: string, base: number, prefix: string, skipHtml: boolean) =>
  [base, skipHtml, text.includes("[^") ? prefix : "", text].join("\n")

function rememberBlock(key: string, parsed: ReactNode) {
  if (key.length > MAX_PARSED_CHARS) return
  if (!parsedBlocks.delete(key)) parsedChars += key.length
  parsedBlocks.set(key, parsed)
  while (parsedChars > MAX_PARSED_CHARS || parsedBlocks.size > MAX_PARSED_BLOCKS) {
    const oldest = parsedBlocks.keys().next().value!
    parsedBlocks.delete(oldest)
    parsedChars -= oldest.length
  }
}

/** `children`, drawn for `node` by a component of ours, in a box that carries
 * where `node` came from in the source, when it has a place there. */
function Sourced({ node, block = false, children }: { node: ExtraProps["node"]; block?: boolean; children: ReactNode }) {
  const source = sourceAttributes(node?.properties)
  if (source[SOURCE_START] === undefined) return children
  return block ? <div {...source}>{children}</div> : <span {...source}>{children}</span>
}

function Pre({ node, children }: { node?: ExtraProps["node"]; children?: ReactNode }) {
  return <Sourced node={node} block><FencedBlock node={node}>{children}</FencedBlock></Sourced>
}

const BlockSource = createContext<string | null>(null)

function useOpenFence(node: ExtraProps["node"]): boolean {
  const streaming = useContext(Streaming)
  const source = useContext(BlockSource)
  const start = node?.position?.start.offset
  const end = node?.position?.end.offset
  if (!streaming) return false
  return source === null || start === undefined || end === undefined || !fenceClosed(source.slice(start, end))
}

function FencedBlock({ node, children }: { node?: ExtraProps["node"]; children?: ReactNode }) {
  const streaming = useContext(Streaming)
  const open = useOpenFence(node)
  const child = Children.toArray(children)[0]
  if (!isValidElement<{ className?: string; children?: ReactNode }>(child)) return <pre>{children}</pre>
  const text = String(child.props.children ?? "").replace(/\n$/, "")
  const language = /language-([^\s]+)/.exec(child.props.className ?? "")?.[1] ?? "text"
  if (language === "mermaid") return <Suspense fallback={<CodeBlock text={text} language={language} />}><Diagram text={text} live={open} /></Suspense>
  if (language === "math") return <Suspense fallback={streaming ? null : <pre>{text}</pre>}><MathText text={text} display /></Suspense>
  return <CodeBlock text={text} language={language} />
}

/** Whether `node` is a footnote reference or backreference the renderer
 * made. Agent text cannot make one: raw HTML in it is never parsed. */
function isFootnoteLink(node: ExtraProps["node"]): boolean {
  const properties = node?.properties ?? {}
  return "dataFootnoteRef" in properties || "dataFootnoteBackref" in properties
}

/** Scrolls to the element `href` names. A button rather than a link, so
 * the page's address, whose fragment carries sign-in codes, never changes. */
function FootnoteLink({ href, id, children }: { href: string; id: string | undefined; children: ReactNode }) {
  return (
    <button
      type="button"
      id={id}
      onClick={() => document.getElementById(href.slice(1))?.scrollIntoView({ block: "center" })}
      className={cn(LINK_STYLE, "leading-none")}
    >
      {children}
    </button>
  )
}

/** Whether text renders inside a link, where another link cannot go. */
const InsideLink = createContext(false)
const NO_PLUGINS: NonNullable<Options["rehypePlugins"]> = []
export const MarkdownPlugins = createContext(NO_PLUGINS)
export const MarkdownLink = createContext<ComponentType<{ href: string; children: ReactNode }> | null>(null)

function Link({ href, children }: { href: string; children: ReactNode }) {
  const openDocs = useContext(DocsLinks)
  const Enhanced = useContext(MarkdownLink)
  if (Enhanced) return <Enhanced href={href}><InsideLink value>{children}</InsideLink></Enhanced>
  return (
    <a
      href={href}
      target="_blank"
      rel="noopener noreferrer"
      className={LINK_STYLE}
      onClick={(event) => followDocsLink(event, href, openDocs)}
    >
      <InsideLink value>{children}</InsideLink>
    </a>
  )
}

/** Whether a local image shows. A Markdown preview without a file of its own
 * turns it off, since its paths start from the file rather than the session. */
export const LocalImages = createContext(true)
/** Where a Markdown file's preview reads an image its text names by a path,
 * which starts from the file's folder: null where it reads none. */
export const ImagesBeside = createContext<((src: string) => FileSource | RevisionSource | null) | null>(null)
/** How a Markdown file's preview follows a link that is no web address: the
 * action for `href`, or null where the link stays text. */
export const LocalLinks = createContext<((href: string) => (() => void) | null) | null>(null)
/** Counts the remote images a preview shows: each calls it with its address
 * while it shows, and the function it returns once it goes. */
export const RemoteImages = createContext<((url: string) => () => void) | null>(null)
/** What a remote image is drawn as once the person allowed a file's preview to
 * load remote content: `fallback` is the image as it shows when blocked. Null,
 * as everywhere outside such a preview, keeps every remote image unfetched. */
export type RemoteImageLoader = ComponentType<{ url: string; alt: string | undefined; fallback: ReactNode }>
export const LoadRemoteImages = createContext<RemoteImageLoader | null>(null)

/** A remote image, unfetched unless a preview loads it: a link to it, or its
 * label inside another link, such as a badge. */
function RemoteImageLink({ url, alt, insideLink }: { url: string; alt: string | undefined; insideLink: boolean }) {
  const count = useContext(RemoteImages)
  const Loader = useContext(LoadRemoteImages)
  useEffect(() => count?.(url), [count, url])
  const label = (
    <>
      <ImageIcon aria-hidden className="mr-1 inline size-4 align-text-bottom" />
      Remote image: {alt || url}
    </>
  )
  const blocked = insideLink ? label : <Link href={url}>{label}</Link>
  return Loader ? <Loader url={url} alt={alt} fallback={blocked} /> : blocked
}

/** A remote image as a link to it, or as its label inside another link. A
 * local one as a thumbnail read through the session's worktree, or beside the
 * Markdown file a preview shows, opening in the viewer. One without a source,
 * as a streaming reply's half-written image has, as its label alone. */
function MarkdownImage({ src, alt }: { src: unknown; alt: string | undefined }) {
  const cwd = useMediaCwd()
  const target = useMediaTarget()
  const local = useContext(LocalImages)
  const beside = useContext(ImagesBeside)
  const insideLink = useContext(InsideLink)
  const resolver = useContext(MediaResolver)
  if (!src) return <span>{alt}</span>
  const resolved = typeof src === "string" ? resolver?.resolve(src) : null
  if (resolved) return <RemoteImage url={resolved} alt={alt} linked={insideLink} />
  const remote = linkable(src)
  if (remote !== null) return <RemoteImageLink url={remote} alt={alt} insideLink={insideLink} />
  if (typeof src !== "string") return <span>{alt}</span>
  const source = beside ? beside(src) : local ? fileSource(markdownImagePath(src, cwd), target) : null
  if (source === null) return <span>{alt}</span>
  return <ImageThumbnail item={{ kind: "image", title: alt || source.path.split("/").at(-1)!, source }} />
}

function fileSource(path: string | null, target: { node: NodeId }): FileSource | null {
  return path === null ? null : { type: "file", path, ...target }
}

/** A link a Markdown file's preview follows itself, to a place in the file or
 * to another file, leaving the page's address alone. */
function LocalLink({ href, follow, children }: { href: string; follow: () => void; children: ReactNode }) {
  return (
    <a href={href} className={LINK_STYLE} onClick={(event) => { event.preventDefault(); follow() }}>
      <InsideLink value>{children}</InsideLink>
    </a>
  )
}

type TaskBoxProps = ComponentProps<"input"> & { "data-task-state"?: string }

/** A task's checkbox, half filled while the task is in progress, which
 * only script can set. */
export function TaskBox(props: TaskBoxProps) {
  const doing = props["data-task-state"] === "doing"
  return <input {...props} ref={box => { if (box) box.indeterminate = doing }} />
}

export const COMPONENTS: Components = {
  p: function Paragraph({ node, children, ...props }) {
    const resolver = useContext(MediaResolver)
    const child = node?.children.length === 1 ? node.children[0] : null
    const href = child?.type === "element" && child.tagName === "a" ? child.properties.href : null
    const bare = child?.type === "element" && child.children.length === 1 && child.children[0]?.type === "text" && child.children[0].value === href
    const url = bare && typeof href === "string" ? resolver?.resolve(href) : null
    return <p {...props}>{url ? <RemoteVideo url={url} fallback={children} /> : children}</p>
  },
  a: function Anchor({ href, id, node, children }) {
    const local = useContext(LocalLinks)
    if (href !== undefined && isFootnoteLink(node)) {
      return (
        <FootnoteLink href={href} id={id}>
          {children}
        </FootnoteLink>
      )
    }
    const target = linkable(href)
    if (target !== null) return <Sourced node={node}><Link href={target}>{children}</Link></Sourced>
    const follow = local && href ? local(href) : null
    if (follow && href) return <Sourced node={node}><LocalLink href={href} follow={follow}>{children}</LocalLink></Sourced>
    return <span id={id} {...sourceAttributes(node?.properties)}>{children}</span>
  },
  img: ({ src, alt, node }) => <Sourced node={node}><MarkdownImage src={src} alt={alt} /></Sourced>,
  picture: ({ children }) => <>{children}</>,
  source: () => null,
  pre: Pre,
  code: InlineCode,
  input: ({ node: _node, ...props }) => <TaskBox {...props} />,
  table: ({ children, node }) => (
    <div className="overflow-x-auto" {...sourceAttributes(node?.properties)}>
      <table>{children}</table>
    </div>
  ),
}

function InlineCode({ children, className, node }: { children?: ReactNode; className?: string; node?: ExtraProps["node"] }) {
  const streaming = useContext(Streaming)
  return className?.includes("math-inline")
    ? <Sourced node={node}><Suspense fallback={streaming ? null : <code>{children}</code>}><MathText text={String(children)} /></Suspense></Sourced>
    : <code className={className} {...sourceAttributes(node?.properties)}>{children}</code>
}

type Density = "compact" | "document"

const RUN_COMPONENTS: Components = { ...COMPONENTS, p: ({ children }) => children }

const ProseRun = memo(function ProseRun({ text, base }: { text: string; base: number }) {
  return <ReactMarkdown remarkPlugins={REMARK_PLUGINS} rehypePlugins={[[rehypeSourceSpans, { base }]]} components={RUN_COMPONENTS}>{text}</ReactMarkdown>
})

function proseRuns(text: string, base: number) {
  if (!PROSE_START.test(text) || /www\./i.test(text)) return null
  const runs: ReactNode[] = []
  let start = 0
  let offset = 0
  for (const word of text.split(" ")) {
    if (!PROSE_WORD.test(word)) return null
    if (offset - start >= RUN_CHARS && PROSE_START.test(word)) {
      runs.push(<ProseRun key={start} text={text.slice(start, offset - 1)} base={base + start} />, " ")
      start = offset
    }
    offset += word.length + 1
  }
  if (!start) return null
  runs.push(<ProseRun key={start} text={text.slice(start)} base={base + start} />)
  return <p {...{ [SOURCE_START]: base, [SOURCE_END]: base + text.length }}>{runs}</p>
}

/** One block of agent text, `base` characters into the whole it is part of. */
const Block = memo(function Block({ text, base = 0, prefix, skipHtml = false, live }: { text: string; base?: number; prefix: string; skipHtml?: boolean; live?: "reveal" | "quiet" }) {
  const extraPlugins = useContext(MarkdownPlugins)
  const key = live || extraPlugins !== NO_PLUGINS ? null : blockKey(text, base, prefix, skipHtml)
  const reveal = live === "reveal" && text.length <= MAX_REVEAL_CHARS
  const runs = live && text.length > MAX_REVEAL_CHARS && extraPlugins === NO_PLUGINS ? proseRuns(text, base) : null
  const parsed = useMemo(() => runs ?? (key === null ? undefined : parsedBlocks.get(key)) ?? ReactMarkdown({
    remarkPlugins: REMARK_PLUGINS,
    rehypePlugins: [rehypeTaskStates, ...extraPlugins, [rehypeSourceSpans, { base }], ...(reveal ? [rehypeStreamReveal] : [])],
    remarkRehypeOptions: { clobberPrefix: prefix },
    components: COMPONENTS,
    skipHtml,
    children: text,
  }), [runs, key, extraPlugins, base, prefix, skipHtml, text, reveal])
  useEffect(() => { if (key !== null) rememberBlock(key, parsed) }, [key, parsed])
  return <BlockSource value={text}>{parsed}</BlockSource>
})

/** A whole Markdown document of the server's own, such as a docs page,
 * drawn as agent text is but spaced as a page. Without math, since its prose
 * holds dollar signs. */
export function MarkdownDocument({ text }: { text: string }) {
  return (
    <div className="markdown" data-density="document">
      <ReactMarkdown remarkPlugins={DOCUMENT_PLUGINS} rehypePlugins={DOCUMENT_REHYPE_PLUGINS} components={COMPONENTS}>
        {text}
      </ReactMarkdown>
    </div>
  )
}

/** Where each of `blocks` starts in the text they split. */
function blockBases(blocks: readonly string[]): number[] {
  let base = 0
  return blocks.map((block) => {
    const start = base
    base += block.length
    return start
  })
}

/** `value` as it was at most `wait` ms ago: each change shows once `wait`
 * passed since the last one shown, however often it changes meanwhile, and
 * the last change always shows. */
function useThrottled(value: string, wait: number, paced: boolean): string {
  const [settled, setSettled] = useState(paced ? null : value)
  if (paced !== (settled === null)) setSettled(paced ? null : value)
  const latest = useRef(value)
  const pending = !paced && settled !== value
  useLayoutEffect(() => {
    latest.current = value
  })
  useEffect(() => {
    if (!pending) {
      return
    }
    const timer = setTimeout(() => setSettled(latest.current), wait)
    return () => clearTimeout(timer)
  }, [pending, settled, wait])
  return settled ?? value
}

/** Agent-written Markdown, a page at a time. Raw HTML in it shows as text,
 * only http(s) and mailto targets and its own footnotes become links, and
 * remote images are never fetched: each shows as a link to it. Text
 * that may define a link reference or footnote parses as one document, since
 * the definition may serve any block. That parse follows the stream every
 * `WHOLE_PARSE_MS` rather than every chunk, so a long reply keeps drawing,
 * and keeps the transcript at its end when it lands. Footnote ids carry a
 * prefix of this text's own, so each jumps within it. `document` density
 * spaces it as a page, the compact default as a chat message. `html`, for
 * documents only, renders the HTML GitHub allows instead of showing it as
 * text, parsing the whole text at once since an HTML block may span blank
 * lines. */
export function Markdown({
  text,
  className,
  density = "compact",
  streaming = false,
  paced = false,
  paginate = true,
  html = false,
  page,
  onTaskToggle,
}: {
  text: string
  className?: string
  density?: Density
  streaming?: boolean
  paced?: boolean
  paginate?: boolean
  html?: boolean
  /** For a file's preview with `html`: the prefix of every id in it, headings given GitHub's
   * anchors under it, and each element marked with where its source starts. The file shows
   * whole, never a page at a time. */
  page?: string
  onTaskToggle?: (offset: number) => void
}) {
  const [pages, setPages] = useState(1)
  const { shown: clipped, hidden, uncounted } = paginate && page === undefined ? clipText(text, pages) : { shown: text, hidden: 0, uncounted: false }
  const shown = useMemo(() => {
    const math = mathDelimiters(clipped)
    return streaming ? streamingText(math) : math
  }, [clipped, streaming])
  const ownPrefix = `${useId()}-`
  const prefix = page ?? ownPrefix
  const document = wholeDocument(clipped)
  const whole = useThrottled(document ? shown : "", WHOLE_PARSE_MS, paced)
  const blocks = useMemo(
    () => (html ? [shown] : wholeDocument(whole) ? [whole] : markdownBlocks(shown)),
    [html, whole, shown]
  )
  const bases = useMemo(() => blockBases(blocks), [blocks])
  const live = useReducedMotion(streaming) ? "quiet" : "reveal"
  const follow = useContext(FollowOutput)
  const host = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    if (!html) holdMarkdownSource(host.current!, blocks.join(""))
  }, [html, blocks])
  useLayoutEffect(follow, [follow, whole])
  useEffect(() => {
    const observer = new ResizeObserver(follow)
    observer.observe(host.current!)
    return () => observer.disconnect()
  }, [follow])
  return (
    <div className="markdown-frame flex flex-col">
      <Streaming value={streaming}><div ref={host} className={cn("markdown relative min-w-0 break-words", className)} data-density={density} data-streaming={streaming || undefined} {...{ [MARKDOWN_SOURCE]: html ? undefined : true }}>
        {html ? (
          <Suspense fallback={<Block text={shown} prefix={prefix} skipHtml />}>
            <HtmlMarkdown text={onTaskToggle ? clipped : shown} prefix={prefix} page={page !== undefined} onTaskToggle={onTaskToggle} />
          </Suspense>
        ) : (
          blocks.map((block, index) => (
            <Block
              key={index}
              text={block}
              base={bases[index]}
              prefix={prefix}
              live={streaming && index >= blocks.length - REVEAL_BLOCKS ? live : undefined}
            />
          ))
        )}
      </div></Streaming>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}
