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
  type ComponentType,
} from "react"
import { ImageIcon } from "lucide-react"
import ReactMarkdown, { type Components, type ExtraProps, type Options } from "react-markdown"
import remarkGfm from "remark-gfm"
import remarkMath from "remark-math"
import { CodeBlock } from "@/chat/code-block"

import { clipText } from "@/chat/budget"
import { DocsLinks, followDocsLink } from "@/docs/links"
import { FollowOutput } from "@/chat/follow"
import { fenceAfter, mathDelimiters, remarkMathGuards } from "@/chat/math-syntax"
import { More } from "@/chat/show-more"
import { cn } from "@/lib/utils"
import { useMediaCwd } from "@/media/context"
import { markdownImagePath } from "@/media/model"
import { ImageThumbnail } from "@/media/row"
import { MediaResolver, RemoteImage, RemoteVideo } from "@/media/remote"
import "@/chat/markdown.css"

const LINKED_PROTOCOLS = new Set(["http:", "https:", "mailto:"])
const LIST_ITEM = /^ {0,3}([-*+]|\d{1,9}[.)])(\s|$)/
const INDENTED = /^\s/
/** Marks text that may define a link reference or footnote, which may serve
 * any block. It also matches text that defines nothing, which only costs a
 * parse of the whole page. */
const DEFINITION = "]:"
/** How often a streaming reply parsed as one document parses again: often
 * enough to read along, seldom enough that the page keeps drawing. */
export const WHOLE_PARSE_MS = 150
const LINK_STYLE = "text-primary underline underline-offset-2"
export const REMARK_PLUGINS = [remarkGfm, remarkMath, remarkMathGuards]
const DOCUMENT_PLUGINS = [remarkGfm]
const Diagram = lazy(() => import("@/chat/mermaid"))
const MathText = lazy(() => import("@/chat/math"))
const HtmlMarkdown = lazy(() => import("@/chat/html-markdown"))

function Pre({ children }: { children?: ReactNode }) {
  const child = Children.toArray(children)[0]
  if (!isValidElement<{ className?: string; children?: ReactNode }>(child)) return <pre>{children}</pre>
  const text = String(child.props.children ?? "").replace(/\n$/, "")
  const language = /language-([^\s]+)/.exec(child.props.className ?? "")?.[1] ?? "text"
  if (language === "mermaid") return <Suspense fallback={<CodeBlock text={text} language={language} />}><Diagram text={text} /></Suspense>
  if (language === "math") return <Suspense fallback={<pre>{text}</pre>}><MathText text={text} display /></Suspense>
  return <CodeBlock text={text} language={language} />
}

/** `href` as a link target when it is an absolute http(s) or mailto URL. */
export function linkable(href: unknown): string | null {
  if (typeof href !== "string") {
    return null
  }
  try {
    const url = new URL(href)
    return LINKED_PROTOCOLS.has(url.protocol) ? url.href : null
  } catch {
    return null
  }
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
export const MarkdownPlugins = createContext<NonNullable<Options["rehypePlugins"]>>([])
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

/** Whether a local image shows. A Markdown file's preview turns it off,
 * since its paths start from the file rather than the session. */
export const LocalImages = createContext(true)

/** A remote image as a link to it, never fetched, or as its label inside
 * another link, such as a badge. A local one as a thumbnail read through the
 * session's worktree, opening in the viewer. */
function MarkdownImage({ src, alt }: { src: unknown; alt: string | undefined }) {
  const cwd = useMediaCwd()
  const local = useContext(LocalImages)
  const insideLink = useContext(InsideLink)
  const resolver = useContext(MediaResolver)
  const resolved = typeof src === "string" ? resolver?.resolve(src) : null
  if (resolved) return <RemoteImage url={resolved} alt={alt} linked={insideLink} />
  const remote = linkable(src)
  if (remote !== null) {
    const label = (
      <>
        <ImageIcon aria-hidden className="mr-1 inline size-4 align-text-bottom" />
        Remote image: {alt || remote}
      </>
    )
    return insideLink ? label : <Link href={remote}>{label}</Link>
  }
  const path = local && typeof src === "string" ? markdownImagePath(src, cwd) : null
  if (path === null) return <span>{alt}</span>
  return <ImageThumbnail item={{ kind: "image", title: alt || path.split("/").at(-1)!, source: { type: "file", path } }} />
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
  a: ({ href, id, node, children }) => {
    if (href !== undefined && isFootnoteLink(node)) {
      return (
        <FootnoteLink href={href} id={id}>
          {children}
        </FootnoteLink>
      )
    }
    const target = linkable(href)
    return target === null ? <span>{children}</span> : <Link href={target}>{children}</Link>
  },
  img: ({ src, alt }) => <MarkdownImage src={src} alt={alt} />,
  picture: ({ children }) => <>{children}</>,
  source: () => null,
  pre: Pre,
  code: ({ children, className }) => className?.includes("math-inline") ? <Suspense fallback={<code>{children}</code>}><MathText text={String(children)} /></Suspense> : (
    <code className={className}>{children}</code>
  ),
  table: ({ children }) => (
    <div className="overflow-x-auto">
      <table>{children}</table>
    </div>
  ),
}

type Density = "compact" | "document"

/**
 * Splits `text` where a blank line ends a top-level block, so a message that
 * grows re-parses only its last block. A blank line inside a code or `$$`
 * fence, or one followed by an indented line or a list item, keeps its block
 * together.
 */
export function markdownBlocks(text: string): string[] {
  const blocks: string[] = []
  let start = 0
  let offset = 0
  let fence: string | null = null
  let afterBlank = false
  for (const line of text.split("\n")) {
    if (afterBlank && line.trim() !== "" && !INDENTED.test(line) && !LIST_ITEM.test(line)) {
      blocks.push(text.slice(start, offset))
      start = offset
    }
    fence = fenceAfter(fence, line)
    afterBlank = fence === null && line.trim() === ""
    offset += line.length + 1
  }
  blocks.push(text.slice(start))
  return blocks
}

const Block = memo(function Block({ text, ids, skipHtml }: { text: string; ids: Options["remarkRehypeOptions"]; skipHtml?: boolean }) {
  const plugins = useContext(MarkdownPlugins)
  return (
    <ReactMarkdown remarkPlugins={REMARK_PLUGINS} rehypePlugins={plugins} remarkRehypeOptions={ids} components={COMPONENTS} skipHtml={skipHtml}>
      {text}
    </ReactMarkdown>
  )
})

/** A whole Markdown document of the server's own, such as a docs page,
 * drawn as agent text is but spaced as a page. Without math, since its prose
 * holds dollar signs. */
export function MarkdownDocument({ text }: { text: string }) {
  return (
    <div className="markdown" data-density="document">
      <ReactMarkdown remarkPlugins={DOCUMENT_PLUGINS} components={COMPONENTS}>
        {text}
      </ReactMarkdown>
    </div>
  )
}

/** `value` as it was at most `wait` ms ago: each change shows once `wait`
 * passed since the last one shown, however often it changes meanwhile, and
 * the last change always shows. */
function useThrottled<T>(value: T, wait: number): T {
  const [settled, setSettled] = useState(value)
  const latest = useRef(value)
  const pending = settled !== value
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
  return settled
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
  html = false,
  onTaskToggle,
}: {
  text: string
  className?: string
  density?: Density
  html?: boolean
  onTaskToggle?: (offset: number) => void
}) {
  const [pages, setPages] = useState(1)
  const { shown: clipped, hidden, uncounted } = clipText(text, pages)
  const shown = useMemo(() => mathDelimiters(clipped), [clipped])
  const prefix = useId()
  const ids = useMemo(() => ({ clobberPrefix: `${prefix}-` }), [prefix])
  const whole = useThrottled(shown, WHOLE_PARSE_MS)
  const blocks = useMemo(
    () => (html ? [shown] : whole.includes(DEFINITION) ? [whole] : markdownBlocks(shown)),
    [html, whole, shown]
  )
  const follow = useContext(FollowOutput)
  useLayoutEffect(follow, [follow, blocks])
  return (
    <div className="flex flex-col">
      <div className={cn("markdown relative min-w-0 break-words", className)} data-density={density}>
        {html ? (
          <Suspense fallback={<Block text={shown} ids={ids} skipHtml />}>
            <HtmlMarkdown text={onTaskToggle ? clipped : shown} prefix={ids.clobberPrefix} onTaskToggle={onTaskToggle} />
          </Suspense>
        ) : (
          blocks.map((block, index) => <Block key={index} text={block} ids={ids} />)
        )}
      </div>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}
