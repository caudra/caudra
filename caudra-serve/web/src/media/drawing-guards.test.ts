import { expect, test } from "bun:test"

import { PNG_URL } from "#web/test/excalidraw"
import { Admission, dropRefusal, pasteRefusal, verifiedImage, type Placed, type Shown } from "./drawing-guards"
import { DROP_REFUSED, EMBED_REFUSED, IMAGE_REFUSED, imageTooLarge, PASTE_REFUSED, UNFILED_IMAGE, WEB_IMAGE_REFUSED } from "./drawing-words"

const PNG = "image/png"
const JPEG = "image/jpeg"
const PNG_BYTES = Uint8Array.from(atob(PNG_URL.slice(PNG_URL.indexOf(",") + 1)), (char) => char.charCodeAt(0))
const MAX_IMAGE_BYTES = 1024
const REFUSED = "refused"
const BOX: Placed = { id: "box", type: "rectangle" }
const PHOTO: Placed = { id: "photo", type: "image", fileId: "photo-file" }
const OTHER_PHOTO: Placed = { id: "other", type: "image", fileId: "other-file" }
const PHOTO_FILE = { id: "photo-file", mimeType: PNG, dataURL: PNG_URL }
const PASTED_PHOTO = { id: "photo", type: "image", fileId: PHOTO_FILE.id }

const file = (type: string) => ({ type })

test.each<[string, { type: string }[], string | null]>([
  ["image files", [file(PNG), file(JPEG), file("image/gif"), file("image/webp")], null],
  ["no file, as a link or text carries", [], DROP_REFUSED],
  ["an SVG", [file("image/svg+xml")], IMAGE_REFUSED],
  ["a library", [file("application/vnd.excalidrawlib+json")], IMAGE_REFUSED],
  ["an image beside a drawing file", [file(PNG), file("application/vnd.excalidraw+json")], IMAGE_REFUSED],
])("a drop of %s", (_, files, refusal) => {
  expect(dropRefusal(files)).toBe(refusal)
})

test.each<[string, File, string | null]>([
  ["a PNG", new File([PNG_BYTES], "dropped.png", { type: PNG }), null],
  ["a PNG named as a drawing", new File([PNG_BYTES], "scene.excalidraw", { type: PNG }), null],
  ["a PNG that claims to be a JPEG", new File([PNG_BYTES], "photo.jpg", { type: JPEG }), IMAGE_REFUSED],
  ["a drawing that claims to be a PNG", new File(['{"type":"excalidraw"}'], "scene.png", { type: PNG }), IMAGE_REFUSED],
  ["a cut PNG", new File([PNG_BYTES.slice(0, -12)], "cut.png", { type: PNG }), IMAGE_REFUSED],
  ["an SVG", new File(["<svg/>"], "drawing.svg", { type: "image/svg+xml" }), IMAGE_REFUSED],
])("an image the editor puts in from %s", async (_, image, refusal) => {
  const verified = await verifiedImage(image)

  if (refusal !== null) return void expect(verified).toBe(refusal)
  if (typeof verified === "string") throw new Error(verified)
  expect([verified.name, verified.type, new Uint8Array(await verified.arrayBuffer())]).toEqual(["image", image.type, PNG_BYTES])
})

test.each<[string, unknown, string | null]>([
  ["plain text", { text: "a note" }, null],
  ["a spreadsheet", { spreadsheet: { title: "Sales", labels: ["a"], values: [1] }, text: "a\t1" }, null],
  ["text from a web page", { mixedContent: [{ type: "text", value: "a note" }] }, null],
  ["the editor's own elements", { elements: [{ type: "rectangle" }, PASTED_PHOTO], files: { [PHOTO_FILE.id]: PHOTO_FILE } }, null],
  ["a deleted image without its file", { elements: [{ ...PASTED_PHOTO, isDeleted: true }] }, null],
  ["web embeds", { elements: [{ type: "embeddable" }] }, EMBED_REFUSED],
  ["images from the web", { mixedContent: [{ type: "imageUrl", value: "https://example.com/a.png" }] }, WEB_IMAGE_REFUSED],
  ["an image without its file", { elements: [PASTED_PHOTO] }, UNFILED_IMAGE],
  ["an image whose file is filed under another id", { elements: [PASTED_PHOTO], files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, id: "other" } } }, PASTE_REFUSED],
  ["an image file at a URL", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: "https://example.com/a.png" } } }, IMAGE_REFUSED],
  ["an image file at a path of this page", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: "/api/workbench/file?path=a.png" } } }, IMAGE_REFUSED],
  ["an image file that claims another type", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, mimeType: JPEG, dataURL: PNG_URL.replace(PNG, JPEG) } } }, IMAGE_REFUSED],
  ["an image file typed apart from its URL", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, mimeType: JPEG } } }, IMAGE_REFUSED],
  ["an SVG image file", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, mimeType: "image/svg+xml", dataURL: "data:image/svg+xml;base64,PHN2Zy8+" } } }, IMAGE_REFUSED],
  ["an image file that is no whole image", { files: { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,iVBORw0KGgo=` } } }, IMAGE_REFUSED],
  ["nothing it can read", null, PASTE_REFUSED],
  ["elements that are no list", { elements: { type: "rectangle" } }, PASTE_REFUSED],
  ["an element that is no object", { elements: ["rectangle"] }, PASTE_REFUSED],
  ["files that are a list", { files: [PHOTO_FILE] }, PASTE_REFUSED],
  ["a file that is no object", { files: { [PHOTO_FILE.id]: PNG_URL } }, PASTE_REFUSED],
  [
    "files that fail to read",
    {
      get files() {
        throw new Error("unreadable")
      },
    },
    PASTE_REFUSED,
  ],
])("a paste of %s", (_, pasted, refusal) => {
  expect(pasteRefusal(pasted, MAX_IMAGE_BYTES)).toBe(refusal)
})

test("a paste of an image file over the bytes an inserted image may hold is refused", () => {
  expect(pasteRefusal({ files: { [PHOTO_FILE.id]: PHOTO_FILE } }, PNG_BYTES.length - 1)).toBe(imageTooLarge(PNG_BYTES.length - 1))
})

/** An admission whose checks wait until the test answers them, and what it asked and refused. */
function admission() {
  const checks: { ids: string[]; answer: (refusal: string | null) => void }[] = []
  const refused: [string[], string][] = []
  const admitting = new Admission<Shown>(
    ({ elements }) => new Promise((answer) => checks.push({ ids: elements.map(({ id }) => id), answer })),
    (ids, reason) => refused.push([[...ids], reason])
  )
  return { admitting, checks, refused }
}

const scene = (elements: Placed[], files: Record<string, unknown> = { [PHOTO_FILE.id]: PHOTO_FILE }): Shown => ({ elements, files })
const settledIds = async (admitting: Admission<Shown>) => (await admitting.settled())?.elements.map(({ id }) => id)

test("the images a drawing opens with need no check, and an image moved is no new image", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX, PHOTO]))
  admitting.change(scene([BOX, { ...PHOTO, x: 10 } as Placed]))

  expect(checks).toEqual([])
  expect(await settledIds(admitting)).toEqual([BOX.id, PHOTO.id])
})

test("an added image goes into what a save writes once its check admits it, and a save waits for the check", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  let saved: string[] | undefined
  const settling = settledIds(admitting).then((ids) => (saved = ids))
  await Promise.resolve()

  expect([checks.map(({ ids }) => ids), saved]).toEqual([[[BOX.id, PHOTO.id]], undefined])
  checks[0].answer(null)
  await settling
  expect(saved).toEqual([BOX.id, PHOTO.id])
})

test("an image whose file has not come waits, and a save leaves it out", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO], {}))

  expect(checks).toEqual([])
  expect(await settledIds(admitting)).toEqual([BOX.id])
})

test("a save waits for an image placed before its file is named, and takes it once its check admits it", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, { ...PHOTO, fileId: null }], {}))
  let saved: string[] | undefined
  const settling = settledIds(admitting).then((ids) => (saved = ids))
  await Promise.resolve()

  expect(saved).toBeUndefined()
  admitting.change(scene([BOX, PHOTO]))
  checks[0].answer(null)
  await settling
  expect(saved).toEqual([BOX.id, PHOTO.id])
})

test("a save waits for images on their way into the editor, and takes what the scene holds once they are in", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  let insert = () => {}
  admitting.arriving(new Promise<void>((done) => (insert = done)).then(() => admitting.change(scene([BOX, PHOTO]))))
  let saved: string[] | undefined
  const settling = settledIds(admitting).then((ids) => (saved = ids))
  await Promise.resolve()

  expect(saved).toBeUndefined()
  insert()
  while (checks.length === 0) await Promise.resolve()
  checks[0].answer(null)
  await settling
  expect(saved).toEqual([BOX.id, PHOTO.id])
})

test("an image refused goes out of the editor and of every save, and again when redo brings it back, without another check", async () => {
  const { admitting, checks, refused } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  checks[0].answer(REFUSED)
  expect(await settledIds(admitting)).toEqual([BOX.id])
  admitting.change(scene([BOX, { ...PHOTO, isDeleted: true }]))
  admitting.change(scene([BOX, PHOTO]))

  expect(refused).toEqual([
    [[PHOTO.id], REFUSED],
    [[PHOTO.id], REFUSED],
  ])
  expect(checks).toHaveLength(1)
  expect(await settledIds(admitting)).toEqual([BOX.id])
})

test("an image undone while its check runs leaves what a save writes", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  admitting.change(scene([BOX]))
  const settling = settledIds(admitting)
  checks[0].answer(null)

  expect(await settling).toEqual([BOX.id])
})

test("images shown together are checked together, and refused together", async () => {
  const { admitting, checks, refused } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO, OTHER_PHOTO], { [PHOTO_FILE.id]: PHOTO_FILE, [OTHER_PHOTO.fileId!]: PHOTO_FILE }))
  checks[0].answer(REFUSED)

  expect(await settledIds(admitting)).toEqual([BOX.id])
  expect([checks.map(({ ids }) => ids), refused]).toEqual([[[BOX.id, PHOTO.id, OTHER_PHOTO.id]], [[[PHOTO.id, OTHER_PHOTO.id], REFUSED]]])
})

test("a check that fails refuses the images it checks", async () => {
  const refused: string[] = []
  const admitting = new Admission<Shown>(
    () => Promise.reject(new Error("failed")),
    (ids) => refused.push(...ids)
  )
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))

  expect(await settledIds(admitting)).toEqual([BOX.id])
  expect(refused).toEqual([PHOTO.id])
})
