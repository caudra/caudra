import { FRAME_FORMAT_VERSION } from "@/browser/schema"
import { computerPath, fenced, type Fence } from "@/computers/api"
import { DESKTOP_PROTOCOL_VERSION, desktopFrameHeaderSchema, desktopMessageSchema, type DesktopClientMessage, type DesktopFrameHeader, type DesktopMessage } from "@/computers/desktop"
import type { Send } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { decodeImage, openViewer, type Viewer, type ViewerListeners, type ViewerReader } from "#web/browser/client"

const DESKTOP_VIEWER_PROTOCOL = "caudra.desktop"

export type DesktopFrame = { header: DesktopFrameHeader; jpeg: Uint8Array }
export type DesktopEvents = ViewerListeners<DesktopMessage, DesktopFrame>

export function decodeDesktopFrame(bytes: Uint8Array): DesktopFrame | null {
  return decodeImage(bytes, desktopFrameHeaderSchema)
}

export function parseDesktopMessage(text: string): DesktopMessage | null {
  try {
    return desktopMessageSchema.parse(JSON.parse(text))
  } catch {
    return null
  }
}

/** Connects a viewer to the desktop of computer `name` on `node`, which the node refuses with `fence` once that computer
 * booted again or another took the name. */
export function connectDesktop(
  send: Send,
  node: NodeId,
  name: string,
  events: DesktopEvents,
  fence?: Fence,
  location: Pick<Location, "protocol" | "host"> = globalThis.location,
): Promise<Viewer<DesktopClientMessage>> {
  const read: ViewerReader<DesktopMessage> = {
    noun: "desktop",
    binary: (bytes) => {
      const frame = decodeDesktopFrame(bytes)
      if (frame) events.frame(frame)
      return !!frame
    },
    text: parseDesktopMessage,
    newer: (message) => message.type === "hello" && (message.protocol !== DESKTOP_PROTOCOL_VERSION || message.frameFormat !== FRAME_FORMAT_VERSION),
  }
  return openViewer<DesktopMessage, DesktopClientMessage>(send, `${computerPath(name, node)}/desktop`, DESKTOP_VIEWER_PROTOCOL, read, events, location, fenced(false, fence))
}
