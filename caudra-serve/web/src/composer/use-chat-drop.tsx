import { useContext, useEffect, useState, type RefObject } from "react"
import { toast } from "sonner"

import { worktreeFileMention, type Attachment, type Draft } from "@/composer/draft"
import { errorMessage } from "@/lib/error-message"
import { within } from "@/lib/paths"
import { StoreContext } from "@/store"
import { WorkbenchError } from "@/workbench/client"
import { hostedWorkbench } from "#web/workbench/editors"
import { useRevealFolder } from "#web/workbench/open"
import { keyOf, sessionWorktree, workbenchClientIn, worktreeRefOf } from "#web/workbench/use-worktree"
import { DropOverlay, useFilesOver } from "#web/workbench/uploads/drop-zone"
import { placeOf, useUploadFlow } from "#web/workbench/uploads/flow"
import { droppedItems, fromDrop, inside, joined, relativeTo } from "#web/workbench/uploads/items"
import { sendFile } from "#web/workbench/uploads/send"
import type { UploadClient } from "#web/workbench/uploads/store"
import { CHAT_UPLOADS, IGNORE_EVERYTHING, splitDrop } from "./drop"

const IGNORE_FILE = ".gitignore"
const DROP_TITLE = "Drop to add to the chat"
const DROP_DETAIL = `Images and PDFs attach. Other files and folders upload to ${CHAT_UPLOADS} and are linked.`
const OUTSIDE_PROJECTS = "Only images and PDFs can be added here, because this session works outside every listed project."

type ChatDrop = {
  /** An element inside the chat, whose pane takes the drop. */
  root: RefObject<HTMLElement | null>
  sessionId: string
  pdf: boolean
  enabled: boolean
  current: () => Draft
  readFiles: (files: File[]) => Promise<void>
  attach: (attachments: Attachment[]) => void
}

/** Files dropped on a chat pane: the ones that fit attach to the draft, the rest upload to
 * {@link CHAT_UPLOADS} in the session's directory, which Git ignores, and each file or folder
 * dropped is linked in the draft once it is there. Answers what the composer renders. */
export function useChatDrop({ root, sessionId, pdf, enabled, current, readFiles, attach }: ChatDrop) {
  const store = useContext(StoreContext)!
  const revealFolder = useRevealFolder()
  const flow = useUploadFlow()
  const [chat, setChat] = useState<HTMLElement | null>(null)
  useEffect(() => setChat(root.current?.closest<HTMLElement>('[data-testid="chat"]') ?? null), [root])
  const dropped = async (transfer: DataTransfer) => {
    const set = await fromDrop("", transfer)
    const { attached, uploaded } = splitDrop(set.files, current(), pdf)
    if (attached.length > 0) void readFiles(attached)
    if (uploaded.length + set.folders.length === 0) return
    const state = store.getState()
    const tree = sessionWorktree(state, sessionId)
    const cwd = state.sessions[sessionId]?.cwd
    if (!tree || !cwd || !within(tree.root, cwd)) {
      toast.error(OUTSIDE_PROJECTS)
      return
    }
    const client = workbenchClientIn(state, tree)
    const folder = joined(relativeTo(tree.root, cwd), CHAT_UPLOADS)
    try {
      await keepIgnored(client, folder)
    } catch (error) {
      toast.error(errorMessage(error))
      return
    }
    const linked = new Set<string>()
    await flow.upload({
      client,
      place: placeOf(tree.root),
      settle: paths => hostedWorkbench(keyOf(tree))?.workbench.settle(paths) ?? Promise.resolve(),
      reveal: path => revealFolder(worktreeRefOf(tree), path),
      finished: paths => {
        const fresh = droppedItems(folder, paths).filter(path => !linked.has(path))
        for (const path of fresh) linked.add(path)
        const links = fresh.flatMap(path => worktreeFileMention(cwd, tree.root, path) ?? [])
        if (links.length > 0) attach(links)
      },
    }, folder, inside(folder, { files: uploaded, folders: set.folders }))
  }
  const box = useFilesOver(chat, transfer => { void dropped(transfer) }, enabled)
  return <>
    {box && <DropOverlay box={box} title={DROP_TITLE} detail={DROP_DETAIL} />}
    {flow.parts}
  </>
}

/** Writes an ignore file into `folder` that keeps everything in it out of Git, unless one is there already. */
async function keepIgnored(client: UploadClient, folder: string) {
  const ignore = new File([IGNORE_EVERYTHING], IGNORE_FILE)
  try {
    await sendFile(client.uploadUrl(joined(folder, IGNORE_FILE), false), client.authorization(), ignore, () => undefined).done
  } catch (error) {
    if (!(error instanceof WorkbenchError && error.status === 409)) throw error
  }
}
