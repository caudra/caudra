import { useContext, useState, type ReactNode } from "react"
import { AtSignIcon, DownloadIcon, FileSearchIcon, FolderInputIcon, XIcon } from "lucide-react"
import { toast } from "sonner"

import { CopyButton } from "#web/components/surfaces/copy-value"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Popover, PopoverBody, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { SAVE_BYTES, SAVE_TO_PROJECT } from "#web/media/artifact-actions"
import { downloadUrl, mediaError } from "#web/media/client"
import { boundedBlob } from "#web/media/resource"
import { SaveToDialog } from "#web/workbench/save-as-dialog"
import { workbenchClientIn, worktreeRefOf } from "#web/workbench/use-worktree"
import { worktreeRef } from "@/center/model"
import { StoreContext, useApp, type AppState } from "@/store"
import { projectsOf } from "@/store/projects"
import { within } from "@/lib/paths"
import type { NodeId } from "@/lib/node"
import { browsable } from "@/workbench/model"
import { READ_ONLY_KIND } from "@/workbench/schema"
import { MAX_IMAGE_BYTES, MAX_TEXT_BYTES, imageRefusal, textAttachment, type Attachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { randomId } from "@/lib/random-id"
import type { browserClient } from "./client"
import { Control } from "./control"
import type { BrowserDownload } from "./model"

export const DOWNLOADS = "Downloads"
export const DOWNLOADS_KEPT = "This project's downloads since the server started. The server keeps each file under Caudra's state directory."
export const OPEN_DOWNLOAD = "Open"
export const COPY_PATH = "Copy path"
export const DOWNLOAD_FILE = "Download"
export const DISMISS = "Dismiss"
export const NOT_ATTACHABLE = "Only images and text files can be added to a session."
export const TOO_LARGE_TO_ATTACH = "This file is too large to add to a session. Save it to the project instead."
export const NOT_IN_FOLDER = "This download is not in the project's Downloads folder, so Caudra cannot open it. Download it instead."
export const TOO_LARGE_TO_SAVE = `This file is over the ${SAVE_BYTES / 1024 / 1024} MiB a project copy can hold. Download it instead.`
const IMAGE_TYPES: Readonly<Record<string, string>> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp"
}
const KIB = 1024

type Client = ReturnType<typeof browserClient>

/** What the user can do with a finished download. `addToChat` says why it cannot when it is a
 * string, and `addLabel` names the session it adds to. */
export type DownloadActions = {
  open: (item: BrowserDownload) => void
  download: (item: BrowserDownload) => void
  save: (item: BrowserDownload) => void
  addToChat: ((item: BrowserDownload) => void) | string
  addLabel: string
}

export function downloadsLabel(count: number) {
  return `${count} ${count === 1 ? "download" : "downloads"}`
}

function stateLabel(item: BrowserDownload) {
  if (item.state === "inProgress") return `${Math.round((item.bytes ?? 0) / KIB)} KB so far`
  if (item.state === "canceled") return "Canceled"
  return `${Math.max(1, Math.round((item.bytes ?? 0) / KIB))} KB`
}

/** The toolbar button with the count of the project's downloads, which lists them. */
export function DownloadsButton({ downloads, actions }: { downloads: BrowserDownload[]; actions: DownloadActions }) {
  return (
    <Popover>
      <PopoverTrigger className="browser-button browser-owner" aria-label={downloadsLabel(downloads.length)} title={DOWNLOADS} data-testid="browser-downloads">
        <StatusPill size="sm" tone="muted" icon={DownloadIcon} label={String(downloads.length)} />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-96 max-w-[calc(100vw-1rem)]" showCloseButton data-testid="browser-downloads-list">
        <PopoverHeader>
          <PopoverTitle>{DOWNLOADS}</PopoverTitle>
          <PopoverDescription className="text-xs">{DOWNLOADS_KEPT}</PopoverDescription>
        </PopoverHeader>
        <PopoverBody className="max-h-80">
          <ul className="flex flex-col gap-2">
            {downloads.toReversed().map((item) => (
              <li key={item.guid} className="flex flex-col gap-1" data-testid="browser-download">
                <div className="flex min-w-0 items-baseline gap-2">
                  <span className="min-w-0 flex-1 truncate text-sm" title={item.name}>{item.name}</span>
                  <span className="shrink-0 text-xs text-muted-foreground">{stateLabel(item)}</span>
                </div>
                {item.state === "completed" && <DownloadActionRow item={item} actions={actions} />}
              </li>
            ))}
          </ul>
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}

/** The notice of a download that just finished, with what the list offers for it. */
export function DownloadNotice({ item, actions, dismiss }: { item: BrowserDownload; actions: DownloadActions; dismiss: () => void }) {
  return (
    <div className="browser-run" data-testid="browser-download-notice">
      <Notice
        tone="info"
        role="status"
        action={
          <>
            <DownloadActionRow item={item} actions={actions} />
            <button className="browser-button" aria-label={DISMISS} title={DISMISS} onClick={dismiss}>
              <XIcon />
            </button>
          </>
        }
      >
        {`Downloaded ${item.name}`}
      </Notice>
    </div>
  )
}

function DownloadActionRow({ item, actions }: { item: BrowserDownload; actions: DownloadActions }) {
  const addToChat = actions.addToChat
  return (
    <div className="flex flex-wrap items-center gap-1">
      <button className="browser-button" onClick={() => actions.open(item)}>
        <FileSearchIcon />
        {OPEN_DOWNLOAD}
      </button>
      {item.path && <CopyButton text={item.path} what="Path" label={COPY_PATH} />}
      <button className="browser-button" onClick={() => actions.download(item)}>
        <DownloadIcon />
        {DOWNLOAD_FILE}
      </button>
      <button className="browser-button" onClick={() => actions.save(item)}>
        <FolderInputIcon />
        {SAVE_TO_PROJECT}
      </button>
      <Control unavailable={typeof addToChat === "string" ? addToChat : null} onClick={() => typeof addToChat !== "string" && addToChat(item)}>
        <AtSignIcon />
        {actions.addLabel}
      </Control>
    </div>
  )
}

/** The file of `item` as the chat takes it: an image by its name's type, else UTF-8 text. */
export async function attachmentOf(item: BrowserDownload, blob: Blob): Promise<Attachment> {
  const imageType = IMAGE_TYPES[item.name.split(".").at(-1)?.toLowerCase() ?? ""]
  if (imageType) {
    const image = new Blob([blob], { type: imageType })
    const refusal = imageRefusal(image)
    if (refusal) throw new Error(refusal)
    const data = toBase64(new Uint8Array(await image.arrayBuffer()))
    return { id: randomId(), kind: "image", name: item.name, size: image.size, mimeType: imageType, data }
  }
  if (blob.size > MAX_TEXT_BYTES) throw new Error(TOO_LARGE_TO_ATTACH)
  let text: string
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(await blob.arrayBuffer())
  } catch {
    throw new Error(NOT_ATTACHABLE)
  }
  return { ...textAttachment(text), name: item.name }
}

/** Opens finished download `item` of project `project` on `node` in Caudra's viewer for its
 * type, from the project's Downloads folder. */
async function openInViewer(state: AppState, node: NodeId, project: string, item: BrowserDownload) {
  const listed = projectsOf(state, node)?.find((candidate) => candidate.id === project)
  const tree = listed && browsable(listed)[0]
  if (!tree || !item.path) throw new Error(NOT_IN_FOLDER)
  const { mounts } = await workbenchClientIn(state, tree).caudraMounts()
  const parent = worktreeRefOf(tree)
  state.setCaudraMounts(parent, mounts)
  const folder = mounts.find((mount) => mount.kind === READ_ONLY_KIND)
  if (!folder || !within(folder.root, item.path)) throw new Error(NOT_IN_FOLDER)
  state.openFile(worktreeRef({ ...parent, worktree: folder.id }), item.path.slice(folder.root.length).replace(/^\/+/, ""), { keep: true })
}

/** What the user can do with the downloads of `client`'s project, `project` on `node`, and the
 * dialog Save to project opens. `attach` adds to the session the page sends to, which `label`
 * names, or says why not. */
export function useDownloadActions(
  client: Client,
  node: NodeId,
  project: string,
  attach: ((attachment: Attachment) => void) | string,
  label: string
): { actions: DownloadActions; dialog: ReactNode } {
  const store = useContext(StoreContext)!
  const openFile = useApp((state) => state.openFile)
  const [saving, setSaving] = useState<{ item: BrowserDownload; blob: Blob } | null>(null)
  const read = async (item: BrowserDownload, limit: number, tooLarge: string) => {
    const { blob, truncated } = await boundedBlob(await client.readDownload(item.guid), limit)
    if (truncated) throw new Error(tooLarge)
    return blob
  }
  const run = (action: () => Promise<unknown>) => {
    action().catch((error: unknown) => toast.error(mediaError(error)))
  }
  const actions: DownloadActions = {
    open: (item) => run(() => openInViewer(store.getState(), node, project, item)),
    download: (item) => run(async () => downloadUrl(await client.downloadLink(item.guid))),
    save: (item) => run(async () => setSaving({ item, blob: await read(item, SAVE_BYTES, TOO_LARGE_TO_SAVE) })),
    addToChat:
      typeof attach === "string"
        ? attach
        : (item) => run(async () => attach(await attachmentOf(item, await read(item, Math.max(MAX_IMAGE_BYTES, MAX_TEXT_BYTES) + 1, TOO_LARGE_TO_ATTACH)))),
    addLabel: label
  }
  const dialog = saving && (
    <SaveToDialog
      title={SAVE_TO_PROJECT}
      description={`Pick where a copy of ${saving.item.name} goes. Caudra makes any missing folders.`}
      suggested={saving.item.name}
      write={(writer, path, hash) => writer.writeBytes(path, saving.blob, hash)}
      saved={(target, path) => {
        setSaving(null)
        toast.success(`Saved ${path}`, { action: { label: OPEN_DOWNLOAD, onClick: () => openFile(worktreeRefOf(target), path) } })
      }}
      close={() => setSaving(null)}
    />
  )
  return { actions, dialog }
}
