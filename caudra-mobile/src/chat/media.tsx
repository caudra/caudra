import { createContext, useContext, useEffect, useState } from "react"
import { Image, Pressable, Text } from "react-native"
import { useStore } from "zustand"
import { createStore } from "zustand/vanilla"

import type { NodeId } from "@/lib/node"
import { SESSION_FIELD, sourceUrl } from "@/media/source"
import type { MediaItem, MediaSource } from "@/media/model"
import type { MediaAccess } from "~/servers/connection"
import { useServers } from "~/servers/provider"

const DEFAULT_ASPECT = 4 / 3
const IMAGE_MAX_HEIGHT = 320
export const NO_PREVIEW = "No preview on this phone"
export const NOT_REACHED = "The image shows once the server proves it is the one this phone paired with"
export const LOADING = "Loading the image…"
const NOT_LOADED = "The image did not load. Tap to try again."
const NO_SERVER = createStore<MediaAccess | null>(() => null)

/** The session the chat shows: the node and instance its media is read
 * from, and the root session the server finds a stored image's reference in. */
export interface MediaScope {
  session: string
  node: NodeId
  instance?: string
}

export const MediaScopeContext = createContext<MediaScope | null>(null)

/** How the shown server's images are read while its address proves it is the paired one. */
function useServerAccess(): MediaAccess | null {
  const { active } = useServers()
  return useStore(active?.media ?? NO_SERVER)
}

/** The path, with its query, the server reads a stored or worktree image at, or null where the phone cannot read it. */
function imagePath(source: MediaSource, scope: MediaScope, origin: string): string | null {
  let path: string
  try {
    path = sourceUrl(source, null, scope.node, scope.instance)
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
  const path = scope === null || access === null ? null : imagePath(source, scope, access.origin)

  useEffect(() => {
    if (access === null || path === null) return
    const controller = new AbortController()
    access.read(path, controller.signal).then(
      (uri) => setRead({ path, uri }),
      () => {
        if (!controller.signal.aborted) setRead({ path, failed: true })
      },
    )
    return () => controller.abort()
  }, [access, path, attempt])

  if (scope === null) return <MediaLabel title={title} detail={NO_PREVIEW} />
  if (read !== null && "uri" in read && (path === null || read.path === path)) return <ChatImage uri={read.uri} title={title} />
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
function ChatImage({ uri, title }: { uri: string; title: string }) {
  const [aspect, setAspect] = useState(DEFAULT_ASPECT)
  return (
    <Image
      testID="chat-image"
      accessibilityLabel={title}
      source={{ uri }}
      resizeMode="contain"
      className="w-full rounded-md bg-muted"
      style={{ aspectRatio: aspect, maxHeight: IMAGE_MAX_HEIGHT }}
      onLoad={({ nativeEvent }) => setAspect(nativeEvent.source.width / nativeEvent.source.height)}
    />
  )
}

function MediaLabel({ title, detail, onPress }: { title: string; detail: string; onPress?: () => void }) {
  return (
    <Pressable testID="media-label" disabled={onPress === undefined} onPress={onPress} className="rounded-md border border-border px-3 py-2">
      <Text className="text-sm text-foreground">{title}</Text>
      <Text className="text-xs text-muted-foreground">{detail}</Text>
    </Pressable>
  )
}

/** An image read through the server, or a line naming media a phone does not preview. */
export function MediaView({ item }: { item: MediaItem }) {
  if (item.kind !== "image") return <MediaLabel title={item.title} detail={NO_PREVIEW} />
  const { source } = item
  if (source.type === "base64") return <ChatImage uri={`data:${source.media_type};base64,${source.data}`} title={item.title} />
  return <ServerImage source={source} title={item.title} />
}
