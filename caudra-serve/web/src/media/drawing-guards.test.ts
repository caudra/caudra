import { expect, test } from "bun:test"

import { PNG_URL } from "#web/test/excalidraw"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { Admission, dropRefusal, imageFileId, pasteRefusal, rekeyPaste, verifiedImage, type Placed, type Shown } from "./drawing-guards"
import { DROP_REFUSED, EMBED_REFUSED, IMAGE_REFUSED, imageTooLarge, PASTE_REFUSED, pasteTooLarge, UNFILED_IMAGE, WEB_IMAGE_REFUSED } from "./drawing-words"

const PNG = "image/png"
const JPEG = "image/jpeg"
const PNG_BYTES = Uint8Array.from(atob(PNG_URL.slice(PNG_URL.indexOf(",") + 1)), (char) => char.charCodeAt(0))
const MAX_IMAGE_BYTES = 1024
const REFUSED = "refused"
const MAX_ROUNDS = 1_000
const BOX: Placed = { id: "box", type: "rectangle" }
const PHOTO: Placed = { id: "photo", type: "image", fileId: "photo-file" }
const OTHER_PHOTO: Placed = { id: "other", type: "image", fileId: "other-file" }
const PHOTO_FILE = { id: "photo-file", mimeType: PNG, dataURL: PNG_URL }
const PASTED_PHOTO = { id: "photo", type: "image", fileId: PHOTO_FILE.id }

const file = (type: string) => ({ type })
/** How many characters the base64 of `bytes` bytes takes, padding and all. */
const base64Length = (bytes: number) => Math.ceil(bytes / 3) * 4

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
  const admitting = new Admission<Shown, Shown>(
    (scene) => scene,
    ({ elements }) => new Promise((answer) => checks.push({ ids: elements.map(({ id }) => id), answer })),
    (ids, reason) => refused.push([[...ids], reason])
  )
  return { admitting, checks, refused }
}

/** Lets the admission run until it asked `count` checks, failing when it never does. */
async function asked(checks: readonly unknown[], count: number) {
  for (let round = 0; round < MAX_ROUNDS && checks.length < count; round++) await Promise.resolve()
  expect(checks).toHaveLength(count)
}

const scene = (elements: Placed[], files: Record<string, unknown> = { [PHOTO_FILE.id]: PHOTO_FILE }): Shown => ({ elements, files })
const settledIds = async (admitting: Admission<Shown, Shown>) => (await admitting.settled())?.elements.map(({ id }) => id)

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
  await asked(checks, 1)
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
  const admitting = new Admission<Shown, Shown>(
    (scene) => scene,
    () => Promise.reject(new Error("failed")),
    (ids) => refused.push(...ids)
  )
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))

  expect(await settledIds(admitting)).toEqual([BOX.id])
  expect(refused).toEqual([PHOTO.id])
})

test("a save after an added image moves, once its check admitted it, waits for a check of the scene it writes", async () => {
  const { admitting, checks } = admission()
  const moved = { ...PHOTO, x: 10 } as Placed
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  checks[0].answer(null)
  admitting.change(scene([BOX, moved]))
  const settling = admitting.settled()
  await asked(checks, 2)
  checks[1].answer(REFUSED)

  expect((await settling)?.elements).toEqual([BOX])
})

test("a check admits only the scene it checked, so a scene that changed while it ran is checked again", async () => {
  const { admitting, checks } = admission()
  const moved = { ...PHOTO, x: 10 } as Placed
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  admitting.change(scene([BOX, moved]))
  const settling = admitting.settled()
  checks[0].answer(null)
  await asked(checks, 2)
  checks[1].answer(null)

  expect((await settling)?.elements).toEqual([BOX, moved])
})

test("a refusal of a scene the editor no longer shows takes nothing out, and the scene it shows is checked", async () => {
  const { admitting, checks, refused } = admission()
  const corrected = { ...PHOTO, x: 10 } as Placed
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  admitting.change(scene([BOX, corrected]))
  checks[0].answer(REFUSED)
  await asked(checks, 2)
  checks[1].answer(null)

  expect([await settledIds(admitting), refused]).toEqual([[BOX.id, PHOTO.id], []])
})

test("images that undo and redo bring together, each admitted apart, are checked together", async () => {
  const { admitting, checks, refused } = admission()
  const files = { [PHOTO_FILE.id]: PHOTO_FILE, [OTHER_PHOTO.fileId!]: PHOTO_FILE }
  admitting.change(scene([BOX], files))
  admitting.change(scene([BOX, PHOTO], files))
  checks[0].answer(null)
  admitting.change(scene([BOX, OTHER_PHOTO], files))
  await asked(checks, 2)
  checks[1].answer(null)
  await admitting.settled()
  admitting.change(scene([BOX, PHOTO, OTHER_PHOTO], files))
  const settling = settledIds(admitting)
  await asked(checks, 3)
  checks[2].answer(REFUSED)

  expect([await settling, checks[2].ids, refused]).toEqual([[BOX.id], [BOX.id, PHOTO.id, OTHER_PHOTO.id], [[[PHOTO.id, OTHER_PHOTO.id], REFUSED]]])
})

test("a scene a check admitted saves again without another check", async () => {
  const { admitting, checks } = admission()
  admitting.change(scene([BOX]))
  admitting.change(scene([BOX, PHOTO]))
  checks[0].answer(null)
  await settledIds(admitting)

  expect([await settledIds(admitting), checks.length]).toEqual([[BOX.id, PHOTO.id], 1])
})

test.each<[string, (admitting: Admission<Shown, Shown>) => void]>([
  ["an image placed without its file", (admitting) => admitting.change(scene([BOX, { ...PHOTO, fileId: null }], {}))],
  ["an image on its way in", (admitting) => admitting.arriving(new Promise(() => {}))],
])("once the editor goes, a save waits no longer for %s, and takes the scene admitted", async (_, arrive) => {
  const { admitting } = admission()
  admitting.change(scene([BOX]))
  arrive(admitting)
  const settling = settledIds(admitting)
  expect(admitting.pending()).toBe(true)
  admitting.release()

  expect([await settling, admitting.pending()]).toEqual([[BOX.id], false])
})

test("a paste whose image files the drawing holds other bytes under, or named as a plain object's own fields, shows its own images under fresh ids", () => {
  const held = { id: PHOTO_FILE.id, mimeType: PNG, dataURL: "data:image/png;base64,other" }
  const same = { ...OTHER_PHOTO, fileId: "same-file" }
  const inherited = { ...OTHER_PHOTO, id: "inherited", fileId: "constructor" }
  const pasted = {
    elements: [BOX, PHOTO, same, inherited],
    files: { [PHOTO_FILE.id]: PHOTO_FILE, "same-file": { ...PHOTO_FILE, id: "same-file" }, constructor: { ...PHOTO_FILE, id: "constructor" } },
  }
  rekeyPaste(pasted, (id, { dataURL }) => id === held.id && dataURL !== held.dataURL)
  const [, photo, kept, renamed] = pasted.elements

  expect([kept.fileId, Object.keys(pasted.files).filter((id) => id !== photo.fileId && id !== renamed.fileId)]).toEqual(["same-file", ["same-file"]])
  for (const { fileId } of [photo, renamed]) {
    expect(fileId).toMatch(/^[0-9a-f]{40}$/)
    expect(pasted.files[fileId!]).toEqual({ ...PHOTO_FILE, id: fileId! })
  }
})

test("an image the drawing holds no other file for goes in under the digest of its bytes, and else under a fresh id", async () => {
  const digest = new Bun.CryptoHasher("sha1").update(PNG_BYTES).digest("hex")

  expect(await imageFileId(PNG_BYTES, () => false)).toBe(digest)
  const fresh = await imageFileId(PNG_BYTES, (id) => id === digest)
  expect([fresh === digest, fresh]).toEqual([false, expect.stringMatching(/^[0-9a-f]{40}$/)])
})

test.each<[string, Record<string, unknown>, string]>([
  ["one image file past the bytes, before it is decoded", { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,${"A".repeat(4 * 1024)}` } }, imageTooLarge(MAX_IMAGE_BYTES)],
  ["one image file a byte past the bytes, before it is decoded", { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,${"A".repeat(base64Length(MAX_IMAGE_BYTES + 1) - 1)}=` } }, imageTooLarge(MAX_IMAGE_BYTES)],
  ["image files past a drawing's bytes together", Object.fromEntries(Array.from({ length: 6 }, (_, at) => [`f${at}`, { id: `f${at}`, mimeType: PNG, dataURL: `data:${PNG};base64,${"A".repeat(4 * 1024 * 1024)}` }])), pasteTooLarge(DRAWING_LIMITS.bytes)],
  ["two image files two bytes past a drawing's bytes together", Object.fromEntries(["f0", "f1"].map((id) => [id, { id, mimeType: PNG, dataURL: `data:${PNG};base64,${"A".repeat(base64Length(DRAWING_LIMITS.bytes / 2 + 1))}` }])), pasteTooLarge(DRAWING_LIMITS.bytes)],
  ["one image file of a few bytes padded past the bytes, before it is decoded", { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,AAAA${"=".repeat(base64Length(MAX_IMAGE_BYTES))}` } }, imageTooLarge(MAX_IMAGE_BYTES)],
  ["image files of a few bytes padded past a drawing's bytes together", Object.fromEntries(["f0", "f1"].map((id) => [id, { id, mimeType: PNG, dataURL: `data:${PNG};base64,AAAA${"=".repeat(base64Length(DRAWING_LIMITS.bytes / 2))}` }])), pasteTooLarge(DRAWING_LIMITS.bytes)],
  ["an image file padded with more than two =", { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,AAAA====` } }, IMAGE_REFUSED],
  ["an image file whose base64 does not come in fours", { [PHOTO_FILE.id]: { ...PHOTO_FILE, dataURL: `data:${PNG};base64,${"A".repeat(base64Length(MAX_IMAGE_BYTES + 1) - 1)}` } }, IMAGE_REFUSED],
])("a paste of %s is refused", (_, files, refusal) => {
  expect(pasteRefusal({ files }, MAX_IMAGE_BYTES)).toBe(refusal)
})
