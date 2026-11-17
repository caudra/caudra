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
import { CodeBlock } from "@/chat/code-block"

import { clipText } from "@/chat/budget"
import { DocsLinks, followDocsLink } from "@/docs/links"
import { FollowOutput } from "@/chat/follow-output"
import { mathDelimiters, remarkMathGuards } from "@/chat/math-syntax"
import { markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { Streaming } from "@/chat/streaming"
import { More } from "@/chat/show-more"
import { rehypeTaskStates } from "@/chat/task-states"
import { cn } from "@/lib/utils"
import { useMediaCwd, useMediaTarget } from "@/media/context"
import { markdownImagePath } from "@/media/model"
import { ImageThumbnail } from "@/media/row"
import { MediaResolver, RemoteImage, RemoteVideo } from "@/media/remote"
import "@/chat/streaming.css"

export { markdownBlocks } from "@/chat/markdown-blocks"

const LINKED_PROTOCOLS = new Set(["http:", "https:", "mailto:"])
/** How often a streaming reply parsed as one document parses again: often
 * enough to read along, seldom enough that the page keeps drawing. */
export const WHOLE_PARSE_MS = 150
export const LINK_STYLE = "text-primary underline underline-offset-2"
export const REMARK_PLUGINS = [remarkGfm, remarkMath, remarkMathGuards]
const DOCUMENT_PLUGINS = [remarkGfm]
const DOCUMENT_REHYPE_PLUGINS = [rehypeTaskStates]
const Diagram = lazy(() => import("@/chat/mermaid"))
const MathText = lazy(() => import("@/chat/math"))
const HtmlMarkdown = lazy(() => import("@/chat/html-markdown"))

function Pre({ children }: { children?: ReactNode }) {
  const streaming = useContext(Streaming)
  const child = Children.toArray(children)[0]
  if (!isValidElement<{ className?: string; children?: ReactNode }>(child)) return <pre>{children}</pre>
  const text = String(child.props.children ?? "").replace(/\n$/, "")
  const language = /language-([^\s]+)/.exec(child.props.className ?? "")?.[1] ?? "text"
  if (language === "mermaid" && !streaming) return <Suspense fallback={<CodeBlock text={text} language={language} />}><Diagram text={text} /></Suspense>
  if (language === "math") return <Suspense fallback={streaming ? null : <pre>{text}</pre>}><MathText text={text} display /></Suspense>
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
  const target = useMediaTarget()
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
  return <ImageThumbnail item={{ kind: "image", title: alt || path.split("/").at(-1)!, source: { type: "file", path, ...target } }} />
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
  code: InlineCode,
  input: ({ node: _node, ...props }) => <TaskBox {...props} />,
  table: ({ children }) => (
    <div className="overflow-x-auto">
      <table>{children}</table>
    </div>
  ),
}

function InlineCode({ children, className }: { children?: ReactNode; className?: string }) {
  const streaming = useContext(Streaming)
  return className?.includes("math-inline")
    ? <Suspense fallback={streaming ? null : <code>{children}</code>}><MathText text={String(children)} /></Suspense>
    : <code className={className}>{children}</code>
}

type Density = "compact" | "document"

const Block = memo(function Block({ text, ids, skipHtml }: { text: string; ids: Options["remarkRehypeOptions"]; skipHtml?: boolean }) {
  const extraPlugins = useContext(MarkdownPlugins)
  const plugins = useMemo(() => [rehypeTaskStates, ...extraPlugins], [extraPlugins])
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
      <ReactMarkdown remarkPlugins={DOCUMENT_PLUGINS} rehypePlugins={DOCUMENT_REHYPE_PLUGINS} components={COMPONENTS}>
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
  streaming = false,
  html = false,
  onTaskToggle,
}: {
  text: string
  className?: string
  density?: Density
  streaming?: boolean
  html?: boolean
  onTaskToggle?: (offset: number) => void
}) {
  const [pages, setPages] = useState(1)
  const { shown: clipped, hidden, uncounted } = clipText(text, pages)
  const shown = useMemo(() => {
    const math = mathDelimiters(clipped)
    return streaming ? streamingText(math) : math
  }, [clipped, streaming])
  const prefix = useId()
  const ids = useMemo(() => ({ clobberPrefix: `${prefix}-` }), [prefix])
  const document = wholeDocument(clipped)
  const whole = useThrottled(document ? shown : "", WHOLE_PARSE_MS)
  const blocks = useMemo(
    () => (html ? [shown] : wholeDocument(whole) ? [whole] : markdownBlocks(shown)),
    [html, whole, shown]
  )
  const follow = useContext(FollowOutput)
  const host = useRef<HTMLDivElement>(null)
  useLayoutEffect(follow, [follow, blocks])
  useEffect(() => {
    const observer = new ResizeObserver(follow)
    observer.observe(host.current!)
    return () => observer.disconnect()
  }, [follow])
  return (
    <div className="markdown-frame flex flex-col">
      <Streaming value={streaming}><div ref={host} className={cn("markdown relative min-w-0 break-words", className)} data-density={density} data-streaming={streaming || undefined}>
        {html ? (
          <Suspense fallback={<Block text={shown} ids={ids} skipHtml />}>
            <HtmlMarkdown text={onTaskToggle ? clipped : shown} prefix={ids.clobberPrefix} onTaskToggle={onTaskToggle} />
          </Suspense>
        ) : (
          blocks.map((block, index) => <Block key={index} text={block} ids={ids} />)
        )}
      </div></Streaming>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}
