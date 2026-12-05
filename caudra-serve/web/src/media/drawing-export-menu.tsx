import { useRef, useState } from "react"
import { DownloadIcon } from "lucide-react"
import { toast } from "sonner"

import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import type { DrawingTarget } from "@/drawing/file"
import { Refused, type Send } from "@/lib/api"
import type { FileSource } from "@/media/model"
import { sourceUrl } from "@/media/source"
import { downloadBlob, mediaError, mediaRequest } from "./client"
import type { PrintOptions } from "./drawing-print"
import { EXPORT, EXPORT_HANDOUT, EXPORT_PDF, EXPORT_PDF_STEPS, EXPORT_PNGS, EXPORT_SLIDE_PNG, EXPORTING, NOT_EXPORTED, PRINT_DIALOG } from "./drawing-words"

/** Where a worktree's drawings export, in place of the `/read` that reads the file. */
const EXPORT_ROUTE = "/drawing/export"
const READ_ROUTE = /\/read$/
const PATH_FIELD = "path"
const JSON_TYPE = "application/json"
const POST = "POST"
const DISPOSITION = "Content-Disposition"
const ENCODED_NAME = /filename\*=UTF-8''([^;]+)/i
const QUOTED_NAME = /filename="([^"]+)"/i
/** The reason a server gives when it has no browser to print in, so the page prints itself. */
export const EXPORT_UNAVAILABLE = "export_unavailable"
const UNAVAILABLE_STATUS = 503
const CSP_NONCE = 'meta[property="csp-nonce"]'
const PRINT_FRAME_CLASS = "pointer-events-none fixed top-0 left-0 size-px border-0 opacity-0"
const MAX_SLUG = 40
const UNTITLED = "slide"

/** What the deck menu exports: the slides as a PDF, with every step, as a handout with the speaker
 * notes, or as PNGs. */
export type DeckExport = "pdf" | "steps" | "handout" | "pngs"
const DECK_EXPORTS: readonly { kind: DeckExport; label: string }[] = [
  { kind: "pdf", label: EXPORT_PDF },
  { kind: "steps", label: EXPORT_PDF_STEPS },
  { kind: "handout", label: EXPORT_HANDOUT },
  { kind: "pngs", label: EXPORT_PNGS },
]

/** What the export endpoint prints for `kind` in `theme`. */
export function deckOptions(kind: DeckExport, theme: PrintOptions["theme"]): PrintOptions {
  return { steps: kind === "steps", theme, notes: kind === "handout" ? "handout" : "none", format: kind === "pngs" ? "png" : "pdf" }
}

/** Where the worktree that holds `file` exports it, and the path it names the file by. */
export function exportRoute(file: FileSource, { tree, node, instance }: DrawingTarget): { url: string; path: string } {
  const [read, query] = sourceUrl(file, tree, node, instance).split("?")
  const fields = new URLSearchParams(query)
  const path = fields.get(PATH_FIELD) ?? file.path
  fields.delete(PATH_FIELD)
  const search = fields.toString()
  return { url: `${read.replace(READ_ROUTE, EXPORT_ROUTE)}${search ? `?${search}` : ""}`, path }
}

/** The file name a `Content-Disposition` header gives, or null. */
export function dispositionName(header: string | null): string | null {
  const encoded = header?.match(ENCODED_NAME)?.[1]
  if (encoded) {
    try {
      return decodeURIComponent(encoded)
    } catch {
      return null
    }
  }
  return header?.match(QUOTED_NAME)?.[1] ?? null
}

/** Whether the server refused an export because it has no browser to print in. */
function unavailable(error: unknown): boolean {
  return error instanceof Refused && error.status === UNAVAILABLE_STATUS && typeof error.details === "object" && error.details !== null && "reason" in error.details && error.details.reason === EXPORT_UNAVAILABLE
}

/** Prints the deck the drawing file `text` holds under `options`, as a document named `name`. */
export type PagePrinter = (text: string, options: PrintOptions, name: string) => Promise<void>

/** Exports the worktree drawing `file`, at the version that hashes to `hash`, and downloads what the
 * server answers, PNGs in a zip however many slides they are. A server with no browser to print in
 * leaves a PDF to `print`, which prints the deck from this page. Answers whether the server's export
 * was downloaded or the page printed. */
export async function downloadDeck(
  file: FileSource,
  target: DrawingTarget,
  { text, hash }: { text: string; hash: string },
  options: PrintOptions,
  { send = mediaRequest, print = printInPage }: { send?: Send; print?: PagePrinter } = {}
): Promise<"downloaded" | "printed"> {
  const { url, path } = exportRoute(file, target)
  try {
    const body = { path, hash, options, ...(options.format === "png" && { zip: true }) }
    const response = await send(url, { method: POST, headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(body) })
    downloadBlob(await response.blob(), dispositionName(response.headers.get(DISPOSITION)) ?? path)
    return "downloaded"
  } catch (error) {
    if (options.format !== "pdf" || !unavailable(error)) throw error
    await print(text, options, fileStem(path))
    return "printed"
  }
}

/** The name of the file at `path` without its folder or extension. */
function fileStem(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1)
  const dot = name.lastIndexOf(".")
  return dot > 0 ? name.slice(0, dot) : name
}

let printFrame: HTMLIFrameElement | null = null

/** Prints the deck in a frame of this page titled `name`, which the browser's print dialog saves as
 * a PDF of that name. The frame shares the page's origin and policy, so its style takes the page's
 * nonce. It goes once printing ends, or when the next print starts in a browser that never says
 * printing ended. */
export async function printInPage(text: string, options: PrintOptions, name: string): Promise<void> {
  printFrame?.remove()
  const [{ printDeck }, { slideSteps }] = await Promise.all([import("./drawing-print"), import("./drawing-export")])
  const frame = document.createElement("iframe")
  printFrame = frame
  frame.className = PRINT_FRAME_CLASS
  frame.title = name
  frame.setAttribute("aria-hidden", "true")
  frame.tabIndex = -1
  document.body.append(frame)
  try {
    const view = frame.contentWindow!
    const doc = frame.contentDocument!
    doc.title = name
    await printDeck(doc, text, options, slideSteps, document.querySelector<HTMLMetaElement>(CSP_NONCE)?.nonce)
    view.addEventListener("afterprint", () => frame.remove(), { once: true })
    toast.info(PRINT_DIALOG)
    view.print()
  } catch (error) {
    frame.remove()
    throw error
  }
}

/** The name a PNG of slide `number`, titled `title`, at `step` when the slide has steps, downloads
 * as, as the server names it, which `fixtures/slide-png-names.json` holds both to. */
export function slidePngName(number: number, title: string, step: number | null): string {
  let slug = ""
  for (const character of title.toLowerCase()) {
    if (/^[a-z0-9]$/.test(character)) slug += character
    else if (slug !== "" && !slug.endsWith("-")) slug += "-"
    if (slug.length === MAX_SLUG) break
  }
  slug = slug.replace(/-+$/, "")
  return `${String(number).padStart(2, "0")}-${slug || UNTITLED}${step === null ? "" : `-${step}`}.png`
}

/** The exports of an open drawing, which its menus share: whether one runs, and how a menu starts
 * one, which shows a failure as a toast. */
export interface Exports {
  busy: boolean
  run: (work: () => Promise<unknown>) => void
}

/** One export at a time for an open drawing, whichever of its menus starts it. */
export function useExports(): Exports {
  const [busy, setBusy] = useState(false)
  const running = useRef(false)
  const run = (work: () => Promise<unknown>) => {
    if (running.current) return
    running.current = true
    setBusy(true)
    void work()
      .catch((error: unknown) => toast.error(`${NOT_EXPORTED}: ${mediaError(error)}`))
      .finally(() => {
        running.current = false
        setBusy(false)
      })
  }
  return { busy, run }
}

/** Keeps the menu open when the page moves focus out of it, as the editor does once it loads. Its
 * keys never move focus out, and a click elsewhere still closes it. */
function keepOpen(event: Event) {
  event.preventDefault()
}

/** The Export menu of a deck: `exportDeck`, when given, makes a PDF or PNGs of the slides, and
 * `slidePng`, when given, downloads the slide shown. While an export of the drawing runs, from this
 * menu or another, the menu waits. */
export function DrawingExportMenu({ exports: { busy, run }, exportDeck, slidePng, className = "media-action" }: { exports: Exports; exportDeck?: (kind: DeckExport) => Promise<unknown>; slidePng?: () => Promise<unknown>; className?: string }) {
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild disabled={busy}>
        <button type="button" className={className} aria-busy={busy} data-testid="drawing-export">
          <DownloadIcon className="size-4" />
          {busy ? EXPORTING : EXPORT}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" onFocusOutside={keepOpen}>
        {exportDeck &&
          DECK_EXPORTS.map(({ kind, label }) => (
            <DropdownMenuItem key={kind} onSelect={() => run(() => exportDeck(kind))}>
              {label}
            </DropdownMenuItem>
          ))}
        {exportDeck && slidePng && <DropdownMenuSeparator />}
        {slidePng && <DropdownMenuItem onSelect={() => run(slidePng)}>{EXPORT_SLIDE_PNG}</DropdownMenuItem>}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
