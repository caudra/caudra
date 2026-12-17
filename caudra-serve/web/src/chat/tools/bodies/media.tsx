import { lazy, Suspense } from "react"
import { PanelRightIcon } from "lucide-react"

import { FileLink } from "#web/chat/file-link"
import { Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { Button } from "#web/components/ui/button"
import { useShowPanel } from "#web/router"
import { ARTIFACTS_PANEL, shownChoice } from "@/media/artifacts"
import { CallChanges } from "#web/media/call-changes"
import { captionLine, savedImageNote } from "#web/media/caption"
import { useMedia } from "#web/media/context"
import { drawingMedia, outputMedia, renderScreenshot, type MediaItem } from "@/media/model"
import { MediaRow } from "#web/media/row"
import { previewRange } from "@/media/sheet"
import { SheetGrid } from "#web/media/sheet-grid"

const DrawingThumbnail = lazy(() => import("#web/media/drawing-thumbnail"))

export const OPEN_IN_ARTIFACTS = "Open in Artifacts"

/** A button that shows, in the Artifacts panel, the version of `item` that the card drawn under
 * `scope` showed, which tells it apart from the versions other calls of its row showed. */
function OpenInArtifacts({ item, scope }: { item: MediaItem; scope: string }) {
  const showPanel = useShowPanel()
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className="pointer-coarse:min-h-11"
      onClick={() => showPanel(ARTIFACTS_PANEL, shownChoice(item, scope))}
    >
      <PanelRightIcon aria-hidden />
      {OPEN_IN_ARTIFACTS}
    </Button>
  )
}

/** The path the call that made an image named, as `view_image` takes it. */
function inputPath(input: unknown): string | undefined {
  if (typeof input !== "object" || input === null || !("path" in input)) return undefined
  return typeof input.path === "string" ? input.path : undefined
}

/** An image's name, size and note on one muted line that opens the viewer,
 * its full path and the tool's own text on hover, and `note` on a quiet line
 * under it; else `text` as the tool wrote it. */
function ImageFigcaption({
  item,
  text,
  path,
  note
}: {
  item: MediaItem
  text: string
  path?: string
  note?: string | null
}) {
  const media = useMedia()
  const caption = captionLine({ text, stored: item.source?.type === "media" ? item.source : undefined, path })
  if (!caption) return text ? <figcaption>{text}</figcaption> : null
  const title = [...new Set([caption.path, text.trim()])].filter((part) => part).join("\n") || undefined
  return (
    <figcaption className="tool-caption">
      {media ? (
        <button type="button" className="text-left hover:underline" title={title} onClick={() => media.open(item)}>
          {caption.line}
        </button>
      ) : (
        <span title={title}>{caption.line}</span>
      )}
      {note && <span className="block font-normal">{note}</span>}
    </figcaption>
  )
}

export function ImageBody({ value, input }: BodyProps<OutputOf<"Image">>) {
  const item = outputMedia({ Image: value })[0]
  return (
    <figure>
      <MediaRow item={item} />
      <ImageFigcaption item={item} text={value.text} path={inputPath(input)} />
    </figure>
  )
}

export function SavedImageBody({ value }: BodyProps<OutputOf<"SavedImage">>) {
  const dimensions = renderScreenshot(value)
  if (dimensions) return <span className="tool-caption" title={value.path}>{dimensions}</span>
  const item = outputMedia({ SavedImage: value })[0]
  return (
    <>
      <figure>
        <MediaRow item={item} />
        <ImageFigcaption item={item} text={value.text} path={value.path} note={savedImageNote(value.text)} />
      </figure>
      <FileLink path={value.path} />
      {value.generated && <p>Generated with {value.generated.model}</p>}
    </>
  )
}

function RenderLink({ item, scope }: { item: MediaItem; scope: string }) {
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="min-w-0 truncate" title={item.title}>{item.title}</span>
      <OpenInArtifacts item={item} scope={scope} />
    </div>
  )
}

export function HtmlBody({ value, scope }: BodyProps<OutputOf<"HtmlRender">>) {
  const [item] = outputMedia({ HtmlRender: value })
  return value.display === "inline" ? <RenderLink item={item} scope={scope} /> : <MediaRow item={item} />
}

export function SvgBody({ value, scope }: BodyProps<OutputOf<"SvgRender">>) {
  return <RenderLink item={outputMedia({ SvgRender: value })[0]} scope={scope} />
}

/** A workbook as a `sheet` call left it: the top left of the sheet it named, the call's note, and
 * a button that shows that version in the Artifacts panel. */
export function SheetBody({ value, scope }: BodyProps<OutputOf<"Sheet">>) {
  const [item] = outputMedia({ Sheet: value })
  return (
    <>
      <figure className="flex flex-col gap-1">
        {value.preview && <SheetGrid preview={value.preview} />}
        <figcaption className="tool-caption flex flex-wrap items-center gap-2">
          <span className="min-w-0 truncate" title={value.path}>
            {value.preview ? `${item.title} · ${previewRange(value.preview)}` : item.title}
          </span>
          <OpenInArtifacts item={item} scope={scope} />
        </figcaption>
      </figure>
      {value.before_media && <CallChanges after={value.media.sha256} before={value.before_media.sha256} kind="workbook" />}
      {value.text && <Text text={value.text} />}
    </>
  )
}

/** A drawing as a `drawing` call read or left it: a picture of that version, framed on the area the
 * call asked to show, its note, and a button that shows that version in the Artifacts panel. The
 * card's header counts the elements the call touched. */
export function DrawingBody({ value, scope }: BodyProps<OutputOf<"Drawing">>) {
  const item = drawingMedia(value)
  return (
    <>
      <figure className="flex flex-col gap-1">
        <Suspense fallback={null}>
          <DrawingThumbnail item={item} hash={value.media.sha256} />
        </Suspense>
        <figcaption className="tool-caption flex flex-wrap items-center gap-2">
          <span className="min-w-0 truncate" title={value.path}>
            {item.title}
          </span>
          <OpenInArtifacts item={item} scope={scope} />
        </figcaption>
      </figure>
      {value.before_media && <CallChanges after={value.media.sha256} before={value.before_media.sha256} kind="drawing" />}
      {value.text && <Text text={value.text} />}
    </>
  )
}

/** A Typst document as a `typst` call compiled, checked or previewed it: the page images a preview
 * rendered, the files a compilation wrote, then the call's note with its diagnostics. The card's
 * header counts pages or errors. */
export function TypstBody({ value }: BodyProps<OutputOf<"Typst">>) {
  return (
    <>
      {outputMedia({ Typst: value }).map((item) => (
        <MediaRow key={item.title} item={item} />
      ))}
      {value.written?.map((path) => <FileLink key={path} path={path} />)}
      <Text text={value.text} />
    </>
  )
}

/** A PDF as a `pdf` call read it: the pages a render drew, the image files `images` wrote, and the
 * second PDF a diff compared, then the call's note. */
export function PdfBody({ value }: BodyProps<OutputOf<"Pdf">>) {
  return (
    <>
      {outputMedia({ Pdf: value }).map((item) => (
        <MediaRow key={item.title} item={item} />
      ))}
      {value.other && <FileLink path={value.other} />}
      {value.written?.map((path) => <FileLink key={path} path={path} />)}
      <Text text={value.text} />
    </>
  )
}

/** A Word, PowerPoint or Excel file as a `docs` call read it: the file a conversion wrote, then the
 * call's note. The card's header counts what the call found. */
export function DocsBody({ value }: BodyProps<OutputOf<"Docs">>) {
  return (
    <>
      {value.written && <FileLink path={value.written} />}
      <Text text={value.text} />
    </>
  )
}

const GRAPH_TEXT_ACTIONS = new Set(["schema", "get", "find", "neighbors", "paths", "evidence", "claims", "facts", "query", "resolve", "queue", "diff"])
const GRAPH_WRITE_ACTIONS = new Set(["patch", "propose", "review"])

/** A graph as a `graph` call read or left it: the file, which opens it, what a write changed, the
 * validator's problems, and a read's answer or a diff's summary. The card's header counts what
 * changed or what the graph holds. */
export function GraphFileBody({ value }: BodyProps<OutputOf<"Graph">>) {
  const problems = value.problems ?? []
  return (
    <>
      <FileLink path={value.path} />
      {GRAPH_WRITE_ACTIONS.has(value.action) && value.media && value.before_media && <CallChanges after={value.media.sha256} before={value.before_media.sha256} kind="graph" />}
      {problems.length > 0 && <Text text={[...problems, ...(value.more_problems ? [`${value.more_problems} more`] : [])].map((problem) => `- ${problem}`).join("\n")} />}
      {GRAPH_TEXT_ACTIONS.has(value.action) && <Text text={value.text} />}
    </>
  )
}
