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
const REMARK_PLUGINS = [remarkGfm, remarkMath, remarkMathGuards]
const DOCUMENT_PLUGINS = [remarkGfm]
const Diagram = lazy(() => import("@/chat/mermaid"))
const MathText = lazy(() => import("@/chat/math"))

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
      className={cn(LINK_STYLE, "cursor-pointer leading-none")}
    >
      {children}
    </button>
  )
}

function Link({ href, children }: { href: string; children: ReactNode }) {
  const openDocs = useContext(DocsLinks)
  return (
    <a
      href={href}
      target="_blank"
      rel="noopener noreferrer"
      className={LINK_STYLE}
      onClick={(event) => followDocsLink(event, href, openDocs)}
    >
      {children}
    </a>
  )
}

/** Whether a local image shows. A Markdown file's preview turns it off,
 * since its paths start from the file rather than the session. */
export const LocalImages = createContext(true)

/** A remote image as a link to it, never fetched. A local one as a
 * thumbnail read through the session's worktree, opening in the viewer. */
function MarkdownImage({ src, alt }: { src: unknown; alt: string | undefined }) {
  const cwd = useMediaCwd()
  const local = useContext(LocalImages)
  const remote = linkable(src)
  if (remote !== null) {
    return (
      <Link href={remote}>
        <ImageIcon aria-hidden className="mr-1 inline size-4 align-text-bottom" />
        Remote image: {alt || remote}
      </Link>
    )
  }
  const path = local && typeof src === "string" ? markdownImagePath(src, cwd) : null
  if (path === null) return <span>{alt}</span>
  return <ImageThumbnail item={{ kind: "image", title: alt || path.split("/").at(-1)!, source: { type: "file", path } }} />
}

const COMPONENTS: Components = {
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
  p: ({ children }) => <p className="my-2 first:mt-0 last:mb-0">{children}</p>,
  h1: ({ children }) => <h1 className="mt-4 mb-2 text-lg font-semibold first:mt-0">{children}</h1>,
  h2: ({ children, className }) => (
    <h2 className={cn("mt-4 mb-2 text-base font-semibold first:mt-0", className)}>
      {children}
    </h2>
  ),
  h3: ({ children }) => <h3 className="mt-3 mb-1 font-semibold first:mt-0">{children}</h3>,
  h4: ({ children }) => <h4 className="mt-3 mb-1 font-semibold first:mt-0">{children}</h4>,
  h5: ({ children }) => <h5 className="mt-3 mb-1 font-semibold first:mt-0">{children}</h5>,
  h6: ({ children }) => <h6 className="mt-3 mb-1 font-semibold first:mt-0">{children}</h6>,
  ul: ({ children }) => <ul className="my-2 list-disc pl-5">{children}</ul>,
  ol: ({ children, start }) => (
    <ol start={start} className="my-2 list-decimal pl-5">
      {children}
    </ol>
  ),
  blockquote: ({ children }) => (
    <blockquote className="my-2 border-l-2 pl-3 text-muted-foreground">{children}</blockquote>
  ),
  pre: Pre,
  code: ({ children, className }) => className?.includes("math-inline") ? <Suspense fallback={<code>{children}</code>}><MathText text={String(children)} /></Suspense> : (
    <code className={cn("rounded bg-muted px-1 py-0.5 font-mono text-[0.9em]", className)}>{children}</code>
  ),
  table: ({ children }) => (
    <div className="my-2 overflow-x-auto">
      <table className="border-collapse text-xs">{children}</table>
    </div>
  ),
  th: ({ children }) => <th className="border px-2 py-1 text-left font-semibold">{children}</th>,
  td: ({ children }) => <td className="border px-2 py-1">{children}</td>,
  hr: () => <hr className="my-3" />,
}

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

const Block = memo(function Block({ text, ids }: { text: string; ids: Options["remarkRehypeOptions"] }) {
  return (
    <ReactMarkdown remarkPlugins={REMARK_PLUGINS} remarkRehypeOptions={ids} components={COMPONENTS}>
      {text}
    </ReactMarkdown>
  )
})

/** A whole Markdown document of the server's own, such as a docs page,
 * drawn as agent text is. Without math, since its prose holds dollar signs. */
export function MarkdownDocument({ text }: { text: string }) {
  return (
    <ReactMarkdown remarkPlugins={DOCUMENT_PLUGINS} components={COMPONENTS}>
      {text}
    </ReactMarkdown>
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
 * prefix of this text's own, so each jumps within it. */
export function Markdown({ text, className }: { text: string; className?: string }) {
  const [pages, setPages] = useState(1)
  const { shown: clipped, hidden, uncounted } = clipText(text, pages)
  const shown = useMemo(() => mathDelimiters(clipped), [clipped])
  const prefix = useId()
  const ids = useMemo(() => ({ clobberPrefix: `${prefix}-` }), [prefix])
  const whole = useThrottled(shown, WHOLE_PARSE_MS)
  const blocks = useMemo(
    () => (whole.includes(DEFINITION) ? [whole] : markdownBlocks(shown)),
    [whole, shown]
  )
  const follow = useContext(FollowOutput)
  useLayoutEffect(follow, [follow, blocks])
  return (
    <div className="flex flex-col">
      <div className={cn("relative min-w-0 break-words", className)}>
        {blocks.map((block, index) => (
          <Block key={index} text={block} ids={ids} />
        ))}
      </div>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}
