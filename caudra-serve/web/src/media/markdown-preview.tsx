import { useCallback, useContext, useEffect, useId, useRef, useState, type RefObject } from "react"

import { ImagesBeside, LocalImages, LocalLinks, Markdown, RemoteImages } from "#web/chat/markdown"
import { cn } from "#web/lib/utils"
import { Download } from "./download"
import type { FileMedia } from "@/media/model"
import { documentLink, imageBeside, PreviewFragment } from "./markdown-links"
import { revealElement, useOutline } from "./markdown-outline"
import { offsetAt, sourceBlocks, topFor } from "./markdown-sync"
import type { PreviewSync } from "./preview-sync"
import { TEXT_CUT, usePreviewText } from "./resource"

export function MarkdownPreviewBody({
  text,
  page,
  onTaskToggle
}: {
  text: string
  page?: string
  onTaskToggle?: (offset: number) => void
}) {
  return (
    <LocalImages value={false}>
      <Markdown
        text={text}
        density="document"
        html
        page={page}
        className="font-sans text-sm leading-normal text-foreground"
        onTaskToggle={onTaskToggle}
      />
    </LocalImages>
  )
}

/** A Markdown file drawn as GitHub draws it, in a column of a reading measure unless `sync`
 * keeps it in step with the editor beside it, where it takes the pane. Images and links beside
 * the file follow it: a link to a place in it scrolls there, and one to another file of its
 * worktree goes to `onOpenFile`, else stays text. `onRemoteImages` hears how many remote images
 * it shows, none of which it fetches. */
export default function MarkdownPreview({
  item,
  contents,
  sync,
  onOpenFile,
  onRemoteImages
}: {
  item: FileMedia
  contents?: string
  sync?: PreviewSync
  onOpenFile?: (path: string, fragment: string | null) => void
  onRemoteImages?: (count: number) => void
}) {
  const { text, truncated, error } = usePreviewText(item, contents)
  const scroller = useRef<HTMLDivElement>(null)
  const article = useRef<HTMLElement>(null)
  const prefix = `${useId()}-`
  const outline = useOutline(scroller, article)
  const source = item.source
  const file = source.type === "media" ? null : source.path
  const reveal = useCallback((id: string) => {
    const element = article.current?.ownerDocument.getElementById(`${prefix}${id}`)
    if (element) revealElement(element)
    return element != null
  }, [prefix])
  const follow = useCallback((href: string) => {
    const link = documentLink(href, file ?? "")
    if (link?.kind === "anchor") return () => { reveal(link.id) }
    return link && file !== null && onOpenFile ? () => onOpenFile(link.path, link.fragment) : null
  }, [file, onOpenFile, reveal])
  const beside = useCallback((src: string) => imageBeside(src, source), [source])
  const [remoteImages, setRemoteImages] = useState(0)
  const countRemote = useCallback(() => {
    setRemoteImages(count => count + 1)
    return () => setRemoteImages(count => count - 1)
  }, [])
  useEffect(() => onRemoteImages?.(remoteImages), [remoteImages, onRemoteImages])
  useFragment(reveal, outline.headings)
  const onScroll = useSyncedScroll(scroller, sync)
  return (
    <>
      <div className="media-toolbar">
        <span className="flex-1 text-xs">Markdown</span>
        {outline.toggle}
        <Download source={item.source} title={item.title} contents={contents} />
      </div>
      <div className="flex min-h-0 flex-1">
        <div ref={scroller} onScroll={onScroll} className="min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain p-4 text-sm">
          <article ref={article} className={cn(!sync && "mx-auto max-w-[80ch]")} aria-label="Markdown preview">
            {text === undefined ? (
              <p role="status">{error ?? "Loading Markdown…"}</p>
            ) : (
              <ImagesBeside value={file === null ? null : beside}>
                <LocalLinks value={follow}>
                  <RemoteImages value={countRemote}>
                    <MarkdownPreviewBody text={text} page={prefix} />
                  </RemoteImages>
                </LocalLinks>
              </ImagesBeside>
            )}
            {truncated && (
              <p role="status">{TEXT_CUT}</p>
            )}
          </article>
        </div>
        {outline.aside}
      </div>
    </>
  )
}

/** Scrolls to the place a link from another file asked for, once it shows. */
function useFragment(reveal: (id: string) => boolean, rendered: unknown) {
  const fragment = useContext(PreviewFragment)
  const reached = useRef(0)
  useEffect(() => {
    if (fragment && reached.current !== fragment.nonce && reveal(fragment.fragment)) reached.current = fragment.nonce
  }, [fragment, reveal, rendered])
}

/** Scrolls `scroller` to each place `sync` asks for, and tells it where the person scrolled to,
 * at most once a frame, leaving out the scroll it made itself. */
function useSyncedScroll(scroller: RefObject<HTMLDivElement | null>, sync: PreviewSync | undefined) {
  const latest = useRef(sync)
  latest.current = sync
  const applied = useRef<number | null>(null)
  const frame = useRef(0)
  const request = sync?.request
  useEffect(() => {
    const box = scroller.current
    if (!box || !request) return
    const { offset, fraction } = request.position
    const top = offset === undefined ? null : topFor(sourceBlocks(box), offset)
    box.scrollTop = top ?? fraction * (box.scrollHeight - box.clientHeight)
    applied.current = box.scrollTop
  }, [scroller, request])
  useEffect(() => () => cancelAnimationFrame(frame.current), [])
  return () => {
    if (!latest.current || frame.current) return
    frame.current = requestAnimationFrame(() => {
      frame.current = 0
      const box = scroller.current
      if (!box) return
      const own = applied.current !== null && Math.abs(box.scrollTop - applied.current) < 1
      applied.current = null
      if (own) return
      const range = box.scrollHeight - box.clientHeight
      latest.current?.report({ fraction: range > 0 ? box.scrollTop / range : 0, offset: offsetAt(sourceBlocks(box), box.scrollTop) ?? undefined })
    })
  }
}
