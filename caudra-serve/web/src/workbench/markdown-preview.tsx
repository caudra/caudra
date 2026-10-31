import ReactMarkdown from "react-markdown"
import remarkGfm from "remark-gfm"

export default function MarkdownPreview({ contents }: { contents: string }) {
  return <article className="wb-markdown min-h-0 flex-1 overflow-auto overscroll-contain p-4 text-sm" aria-label="Markdown preview">
    <ReactMarkdown remarkPlugins={[remarkGfm]} components={{ img: ({ alt }) => <span className="text-muted-foreground">[Image{alt ? `: ${alt}` : ""}]</span>, a: ({ children, href }) => <a href={href} target="_blank" rel="noreferrer">{children}</a> }}>{contents}</ReactMarkdown>
  </article>
}
