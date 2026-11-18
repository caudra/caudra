import { createContext, useContext, useState } from "react"
import { Image, Pressable, Text, type ImageURISource } from "react-native"
import { useStore } from "zustand"

import type { NodeId } from "@/lib/node"
import { SESSION_FIELD, sourceUrl } from "@/media/source"
import type { ImageSource, MediaItem } from "@/media/model"
import { DEVICE_TOKEN } from "@/store"
import { useServers } from "~/servers/provider"

const AUTHORIZATION = "Authorization"
const DEFAULT_ASPECT = 4 / 3
const IMAGE_MAX_HEIGHT = 320
const NO_PREVIEW = "No preview on this phone"
const NOT_LOADED = "The image did not load. Tap to try again."

/** The session the chat shows: the node and instance its media is read
 * from, and the root session the server finds a stored image's reference in. */
export interface MediaScope {
  session: string
  node: NodeId
  instance?: string
}

export const MediaScopeContext = createContext<MediaScope | null>(null)

/** Where the shown server answers, and the header that signs a read in. */
function useServerAccess(): { origin: string; headers: Record<string, string> } | null {
  const { registry, active } = useServers()
  const origin = useStore(registry.state, (state) => {
    const server = state.servers.find((known) => known.id === active?.id)
    return server?.lastWorking ?? server?.addresses[0]?.url ?? null
  })
  if (active === null || origin === null) return null
  const token = registry.storageFor(active.id).getItem(DEVICE_TOKEN)
  return { origin, headers: token === null ? {} : { [AUTHORIZATION]: `Bearer ${token}` } }
}

/** The address `source` is read from, signed in, or null where the phone cannot read it. */
function imageUri(source: ImageSource, scope: MediaScope, access: { origin: string; headers: Record<string, string> }): ImageURISource | null {
  if (source.type === "base64") return { uri: `data:${source.media_type};base64,${source.data}` }
  let path: string
  try {
    path = sourceUrl(source, null, scope.node, scope.instance)
  } catch {
    return null
  }
  const url = new URL(path, access.origin)
  if (source.type === "media") url.searchParams.set(SESSION_FIELD, scope.session)
  return { uri: url.href, headers: access.headers }
}

/** Tells one read of an image from another: its address and the header that signs it in. */
function readKey(uri: ImageURISource): string {
  return `${uri.uri}\n${uri.headers?.[AUTHORIZATION] ?? ""}`
}

function ChatImage({ source, title }: { source: ImageSource; title: string }) {
  const scope = useContext(MediaScopeContext)
  const access = useServerAccess()
  const [aspect, setAspect] = useState(DEFAULT_ASPECT)
  const [failed, setFailed] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const uri = scope === null || access === null ? null : imageUri(source, scope, access)
  if (uri === null) return <MediaLabel title={title} detail={NO_PREVIEW} />
  const key = readKey(uri)
  if (failed === key) {
    const retry = () => {
      setFailed(null)
      setAttempt(attempt + 1)
    }
    return <MediaLabel title={title} detail={NOT_LOADED} onPress={retry} />
  }
  return (
    <Image
      key={attempt}
      testID="chat-image"
      accessibilityLabel={title}
      source={uri}
      resizeMode="contain"
      className="w-full rounded-md bg-muted"
      style={{ aspectRatio: aspect, maxHeight: IMAGE_MAX_HEIGHT }}
      onLoad={({ nativeEvent }) => setAspect(nativeEvent.source.width / nativeEvent.source.height)}
      onError={() => setFailed(key)}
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
  if (item.kind === "image") return <ChatImage source={item.source} title={item.title} />
  return <MediaLabel title={item.title} detail={NO_PREVIEW} />
}
