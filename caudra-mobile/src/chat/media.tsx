import { createContext, useContext, useEffect, useRef, useState } from "react"
import { Image, Modal, Pressable, Text, View } from "react-native"
import { SafeAreaView } from "react-native-safe-area-context"
import { useStore } from "zustand"
import { createStore } from "zustand/vanilla"

import type { NodeId } from "@/lib/node"
import { SESSION_FIELD, sourceUrl, type MediaWorktree } from "@/media/source"
import { mediaKey, type MediaItem, type MediaSource } from "@/media/model"
import { errorMessage } from "@/lib/error-message"
import { nativeNotifier } from "~/servers/notifier"
import { openDocument } from "~/chat/open-document"
import { openSessionFile } from "~/workbench/open-file"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import type { MediaAccess } from "~/servers/connection"
import { useServers } from "~/servers/provider"

const DEFAULT_ASPECT = 4 / 3
const IMAGE_MAX_HEIGHT = 320
export const NO_PREVIEW = "No preview on this phone"
export const NOT_REACHED = "The image shows once the server proves it is the one this phone paired with"
export const LOADING = "Loading the image…"
const NOT_LOADED = "The image did not load. Tap to try again."
const NO_SERVER = createStore<MediaAccess | null>(() => null)
const DOCUMENT_LABELS = { audio: "Audio", video: "Video", csv: "CSV", tsv: "TSV", markdown: "Markdown", html: "HTML", svg: "SVG", pdf: "PDF", sheet: "Spreadsheet", drawing: "Drawing" }

/** The session the chat shows: the node and instance its media is read
 * from, and the root session the server finds a stored image's reference in. */
export interface MediaScope {
  session: string
  node: NodeId
  instance?: string
  cwd?: string | null
  tree?: MediaWorktree | null
}

export const MediaScopeContext = createContext<MediaScope | null>(null)

/** How the shown server's images are read while its address proves it is the paired one. */
function useServerAccess(): MediaAccess | null {
  const { active } = useServers()
  return useStore(active?.media ?? NO_SERVER)
}

/** The path, with its query, the server reads a stored or worktree image at, or null where the phone cannot read it. */
function mediaPath(source: MediaSource, scope: MediaScope, origin: string): string | null {
  let path: string
  try {
    path = sourceUrl(source, scope.tree, scope.node, scope.instance)
  } catch {
    return null
  }
  const url = new URL(path, origin)
  if (source.type === "media") url.searchParams.set(SESSION_FIELD, scope.session)
  return url.pathname + url.search
}

/** What one read of an image came to: its data URI, or that it failed. */
type Read = { path: string; uri: string } | { path: string; failed: true }

function ServerImage({ source, title }: { source: MediaSource; title: string }) {
  const scope = useContext(MediaScopeContext)
  const access = useServerAccess()
  const [read, setRead] = useState<Read | null>(null)
  const [attempt, setAttempt] = useState(0)
  const path = scope === null || access === null ? null : mediaPath(source, scope, access.origin)

  useEffect(() => {
    if (access === null || path === null) return
    const controller = new AbortController()
    access.read(path, controller.signal, attempt > 0).then(
      (uri) => setRead({ path, uri }),
      () => {
        if (!controller.signal.aborted) setRead({ path, failed: true })
      },
    )
    return () => controller.abort()
  }, [access, path, attempt])

  if (scope === null) return <MediaLabel title={title} detail={NO_PREVIEW} />
  if (read !== null && "uri" in read && (path === null || read.path === path)) return <ChatImage uri={read.uri} title={title} onError={() => setRead({ path: read.path, failed: true })} />
  if (access === null) return <MediaLabel title={title} detail={NOT_REACHED} />
  if (path === null) return <MediaLabel title={title} detail={NO_PREVIEW} />
  if (read?.path === path && "failed" in read) {
    const retry = () => {
      setRead(null)
      setAttempt(attempt + 1)
    }
    return <MediaLabel title={title} detail={NOT_LOADED} onPress={retry} />
  }
  return <MediaLabel title={title} detail={LOADING} />
}

/** An image already in the phone's memory, which carries no credential. */
function ChatImage({ uri, title, onError }: { uri: string; title: string; onError?: () => void }) {
  const [aspect, setAspect] = useState(DEFAULT_ASPECT)
  const [open, setOpen] = useState(false)
  const [failed, setFailed] = useState(false)
  const fail = () => {
    setOpen(false)
    if (onError) onError()
    else setFailed(true)
  }
  if (failed) return <MediaLabel title={title} detail={NOT_LOADED} onPress={() => setFailed(false)} />
  return (
    <>
      <Pressable accessibilityRole="button" accessibilityLabel={`Open image: ${title}`} onPress={() => setOpen(true)}>
        <Image testID="chat-image" accessibilityLabel={title} source={{ uri }} resizeMode="contain" resizeMethod="resize" onError={fail}
          className="w-full rounded-md bg-muted" style={{ aspectRatio: aspect, maxHeight: IMAGE_MAX_HEIGHT }}
          onLoad={({ nativeEvent }) => setAspect(nativeEvent.source.width / nativeEvent.source.height)} />
      </Pressable>
      {open && <Modal onRequestClose={() => setOpen(false)}>
        <SafeAreaView style={{ flex: 1 }}>
          <View className="flex-1 bg-background p-2">
            <View className="flex-row items-center justify-between">
              <Text numberOfLines={2} className="flex-1 text-foreground">{title}</Text>
              <IconButton icon={icons.close} label="Close" onPress={() => setOpen(false)} />
            </View>
            <Image testID="full-screen-image" accessibilityLabel={title} source={{ uri }} resizeMode="contain" onError={fail} className="w-full flex-1" />
          </View>
        </SafeAreaView>
      </Modal>}
    </>
  )
}

function MediaLabel({ title, detail, onPress }: { title: string; detail: string; onPress?: () => void }) {
  return (
    <Pressable testID="media-label" accessibilityRole={onPress ? "button" : undefined} disabled={onPress === undefined} onPress={onPress} className="rounded-md border border-border px-3 py-2">
      <Text className="text-sm text-foreground">{title}</Text>
      <Text className="text-xs text-muted-foreground">{detail}</Text>
    </Pressable>
  )
}

function DocumentCard({ item }: { item: Exclude<MediaItem, { kind: "image" }> }) {
  const scope = useContext(MediaScopeContext)
  const access = useServerAccess()
  const { active } = useServers()
  const [opening, setOpening] = useState(false)
  const pending = useRef<AbortController | null>(null)
  const { source } = item
  const path = source && scope && access && mediaPath(source, scope, access.origin)
  useEffect(() => () => pending.current?.abort(), [active?.id, path, scope?.session])
  const inEditor = source?.type === "file" && ["csv", "tsv", "markdown", "svg"].includes(item.kind)
  const available = active && scope && (inEditor || path)
  const open = async () => {
    if (!available || pending.current) return
    const controller = new AbortController()
    pending.current = controller
    setOpening(true)
    try {
      if (inEditor) await openSessionFile(active.store, scope.session, source.path)
      else if (path) await openDocument(active.id, await active.request(path, { signal: controller.signal }), item, controller.signal)
    } catch (error) { if (!controller.signal.aborted) nativeNotifier.error(errorMessage(error)) }
    finally { pending.current = null; setOpening(false) }
  }
  const detail = item.kind === "pdf" && item.pages > 0 ? `PDF · ${item.pages} pages` : DOCUMENT_LABELS[item.kind]
  return <MediaLabel title={item.title} detail={available ? detail : NO_PREVIEW} onPress={available && !opening ? open : undefined} />
}

export function MediaView({ item }: { item: MediaItem }) {
  if (item.kind !== "image") return <DocumentCard item={item} />
  const { source } = item
  if (source.type === "base64") return <ChatImage uri={`data:${source.media_type};base64,${source.data}`} title={item.title} />
  return <ServerImage source={source} title={item.title} />
}

export function MediaList({ items }: { items: readonly MediaItem[] }) {
  return items.map((item) => <MediaView key={mediaKey(item)} item={item} />)
}
