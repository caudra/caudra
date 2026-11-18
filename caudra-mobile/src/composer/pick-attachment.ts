import { getDocumentAsync } from "expo-document-picker"
import { File } from "expo-file-system"
import { launchCameraAsync, launchImageLibraryAsync, requestCameraPermissionsAsync } from "expo-image-picker"

import { byteLength, IMAGE_TYPES, MAX_TEXT_BYTES, readAttachment, TEXT_TOO_LARGE, type Attachment } from "@/composer/draft"
import { randomId } from "@/lib/random-id"

export const PICK_SOURCES = ["Camera", "Photos", "File"] as const
export type PickSource = typeof PICK_SOURCES[number]
const CAMERA_DENIED = "Allow camera access to take a photo, or attach one from Photos."

/** A file on the phone, with the name and type its source gave when it gave them. */
export interface LocalFile {
  uri: string
  name?: string | null
  type?: string | null
}

export async function pickAttachment(source: PickSource, pdfNotice: string | null): Promise<Attachment | null> {
  if (source === "File") {
    const result = await getDocumentAsync({ type: [...IMAGE_TYPES, "text/*", "application/json", "application/pdf"], copyToCacheDirectory: true })
    if (result.canceled) return null
    const [asset] = result.assets
    return fileAttachment({ uri: asset.uri, name: asset.name, type: asset.mimeType }, pdfNotice)
  }
  if (source === "Camera" && !(await requestCameraPermissionsAsync()).granted) throw new Error(CAMERA_DENIED)
  const pick = source === "Camera" ? launchCameraAsync : launchImageLibraryAsync
  const result = await pick({ mediaTypes: ["images"], quality: 1 })
  if (result.canceled) return null
  const [asset] = result.assets
  return fileAttachment({ uri: asset.uri, name: asset.fileName, type: asset.mimeType }, pdfNotice)
}

/** Reads a local file as an attachment: text and JSON as text, PDFs while the server takes them, and images. */
export async function fileAttachment({ uri, name: label, type: given }: LocalFile, pdfNotice: string | null): Promise<Attachment> {
  const file = new File(uri)
  const size = file.size
  const type = given || file.type
  const name = label || file.name
  if (type.startsWith("text/") || type === "application/json") {
    if (size > MAX_TEXT_BYTES) throw new Error(TEXT_TOO_LARGE)
    const text = await file.text()
    return { kind: "text", id: randomId(), name, text, size: byteLength(text) }
  }
  if (type === "application/pdf" && pdfNotice) throw new Error(pdfNotice)
  return readAttachment({ name, type, size, base64: () => file.base64() }, pdfNotice === null)
}
