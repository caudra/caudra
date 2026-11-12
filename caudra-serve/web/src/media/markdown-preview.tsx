import { LocalImages, Markdown } from "@/chat/markdown"
import { Download } from "./download"
import type { FileMedia } from "./model"
import { usePreviewText } from "./resource"

export default function MarkdownPreview({
  item,
  contents
}: {
  item: FileMedia
  contents?: string
}) {
  const { text, truncated, error } = usePreviewText(item, contents)
  return (
    <>
      <div className="media-toolbar">
        <span className="flex-1 text-xs">Markdown</span>
        <Download source={item.source} title={item.title} contents={contents} />
      </div>
      <article
        className="min-h-0 flex-1 overflow-auto overscroll-contain p-4 text-sm"
        aria-label="Markdown preview"
      >
        {text === undefined ? (
          <p role="status">{error ?? "Loading Markdown…"}</p>
        ) : (
          <LocalImages value={false}>
            <Markdown text={text} density="document" html />
          </LocalImages>
        )}
        {truncated && (
          <p role="status">Showing the first 2 MiB. Download to read the whole file.</p>
        )}
      </article>
    </>
  )
}
