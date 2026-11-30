import { expect, spyOn, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { join, resolve } from "node:path"

import {
  BUILDS,
  CAPTION,
  excalidrawBuild,
  excalidrawLockdown,
  FORGET_HISTORY,
  FORGOTTEN,
  INSERT_IMAGES,
  LINK_HREF,
  lockedDown,
  NEVER_LOCKED,
  NEVER_PICKED,
  OFFER_SELECTION,
  OFFERED_ITEM,
  SHOWN_HEIGHT,
  UNLOCKED_ENTRY,
  WATCH_INSERTS,
  type Build,
} from "./excalidraw-lockdown"

const PACKAGE = resolve(import.meta.dirname, "../node_modules/@excalidraw/excalidraw/dist")
/** How each build names the Library's tab in the default sidebar. */
const LIBRARY_TAB: Record<Build, string> = { dev: "tab: LIBRARY_SIDEBAR_TAB2", prod: "tab:L3" }
/** How each build adds the Help dialog's header, which links to the web. */
const HELP_HEADER: Record<Build, string> = { dev: "jsx154(Header, {})", prod: "X(Tne,{})" }
/** How each build draws the previews of a pasted spreadsheet's charts and its plain text. */
const PASTE_PREVIEWS: Record<Build, readonly string[]> = {
  dev: [
    'type: "canvas",\n        data: {\n          elements,\n          files: null\n        },\n        config: {\n          scale: __caudraPreviewScale(previewNode),',
    'type: "canvas",\n        data: {\n          elements: [textElement],\n          files: null\n        },\n        config: {\n          scale: __caudraPreviewScale(previewNode),',
  ],
  prod: ['type:"canvas",data:{elements:s,files:null},config:{scale:__caudraPreviewScale(c),', 'type:"canvas",data:{elements:[r],files:null},config:{scale:__caudraPreviewScale(i),'],
}
/** How each build reports a paste as it starts. */
const WATCHED_PASTE: Record<Build, string> = { dev: '"pasteFromClipboard", __caudraWatchedPaste(this, withBatchedUpdates,', prod: '"pasteFromClipboard",__caudraWatchedPaste(this,Ge,' }
/** Where each build defines how it sizes an image that goes in, and what follows it. */
const IMAGE_SIZING: Record<Build, readonly [string, string]> = {
  dev: ['__publicField(this, "getImageNaturalDimensions", ', ');\n    /** updates image cache'],
  prod: ['y(this,"getImageNaturalDimensions",', ');y(this,"updateImageCache"'],
}
const SHOWN = 800
const NATURAL = { naturalWidth: 300, naturalHeight: 200 }
const PLACEHOLDER = { x: 0, y: 0, width: 100, height: 100 }
const LAUNCH_CONSUMER: Record<Build, string> = {
  dev: '"launchQueue" in this.ownerWindow && "LaunchParams" in this.ownerWindow',
  prod: '"launchQueue"in this.ownerWindow&&"LaunchParams"in this.ownerWindow',
}

function entry(build: Build): string {
  return readFileSync(`${PACKAGE}/${build}/index.js`, "utf8")
}

test.each(BUILDS)("the pinned %s build locks down whole", (build) => {
  const locked = lockedDown(entry(build), build)
  expect(locked).not.toContain(LIBRARY_TAB[build])
  expect(locked).not.toContain(LAUNCH_CONSUMER[build])
  expect(locked).not.toContain(HELP_HEADER[build])
  for (const preview of PASTE_PREVIEWS[build]) expect(locked).toContain(preview)
  expect(locked).toContain(`window.${LINK_HREF}?.(`)
  expect(locked).toContain(`${INSERT_IMAGES}:`)
  expect(locked).toContain(`${WATCH_INSERTS}:`)
  expect(locked).toContain(WATCHED_PASTE[build])
})

test.each(BUILDS)("a %s build without a place an edit expects fails the lockdown", (build) => {
  expect(() => lockedDown(entry(build).replace(LIBRARY_TAB[build], ""), build)).toThrow("Library")
})

/** How the locked-down `build` sizes an image that goes in, as an editor in `state` does that last
 * showed at `shown`. */
function imageSizing(build: Build, state: { height: number }, shown?: number) {
  const locked = lockedDown(entry(build), build)
  const [before, after] = IMAGE_SIZING[build]
  const start = locked.indexOf(before) + before.length
  const sizing = locked.slice(start, locked.indexOf(after, start))
  const editor = { state: { ...state, zoom: { value: 1 } }, [SHOWN_HEIGHT]: shown }
  return new Function(`return function () { return ${sizing} }`)().call(editor) as (element: typeof PLACEHOLDER, image: typeof NATURAL) => { width: number; height: number }
}

test.each<[string, number, number | undefined, number]>([
  ["shown", SHOWN, undefined, NATURAL.naturalHeight],
  ["hidden after it showed", 0, SHOWN, NATURAL.naturalHeight],
  ["hidden after it showed small", 0, 300, 150],
  ["never shown", 0, undefined, NATURAL.naturalHeight],
])("the %s editor gives an image a size it shows at", (_, height, shown, expected) => {
  for (const build of BUILDS) expect(imageSizing(build, { height }, shown)(PLACEHOLDER, NATURAL).height, build).toBe(expected)
})

test.each(BUILDS)("the %s build keeps the height the editor last showed at", (build) => {
  const locked = lockedDown(entry(build), build)
  expect(locked.match(new RegExp(`this\\.${SHOWN_HEIGHT} ?= ?\\w+[;)]`, "g"))).toHaveLength(1)
})

/** Where each build's locked-down Paste action of the context menu runs, and what its code names. */
const MENU_PASTE: Record<Build, { body: readonly [string, string]; params: string; names: readonly string[] }> = {
  dev: {
    body: ["pasteUnwatched: async (elements, appState, data, app) => {", "\n  },\n  // don't supply a shortcut"],
    params: "elements, appState, data, app",
    names: ["readSystemClipboard", "createPasteEvent", "isFirefox2", "CaptureUpdateAction18", "t"],
  },
  prod: { body: ["pasteUnwatched:async(t,e,n,o)=>{", "},keyTest:void 0}),pc=G("], params: "t, e, n, o", names: ["P0", "k0", "Iz", "xn", "h"] },
}
const FROM_MENU = "__caudraFromMenu"
const READ_FAILED = "errors.asyncPasteFailedOnRead"
const CLIPBOARD = { "text/plain": "pasted" }

type MenuPasteApp = { unmounted: boolean; state: Record<string, unknown>; clipboard: { pasteFromClipboard: (event: unknown) => void } }
type MenuPasteResult = { appState?: Record<string, unknown> }

/** The locked-down `build`'s Paste action of the context menu, reading the clipboard with `read`. */
function menuPaste(build: Build, read: () => Promise<unknown>): (elements: unknown[], appState: unknown, data: null, app: MenuPasteApp) => Promise<MenuPasteResult> {
  const locked = lockedDown(entry(build), build)
  const { body: [before, after], params, names } = MENU_PASTE[build]
  const start = locked.indexOf(before) + before.length
  const code = locked.slice(start, locked.indexOf(after, start))
  return new Function(...names, FROM_MENU, `return async (${params}) => {${code}}`)(read, (event: unknown) => event, false, { EVENTUALLY: "eventually" }, (key: string) => key, (event: unknown) => event)
}

/** An editor, gone or not, whose state is `state`, and the pastes its clipboard took. */
function pasteTarget(unmounted: boolean, state: Record<string, unknown> = {}): { app: MenuPasteApp; pasted: unknown[] } {
  const pasted: unknown[] = []
  return { app: { unmounted, state, clipboard: { pasteFromClipboard: (event) => void pasted.push(event) } }, pasted }
}

test.each(BUILDS)("the %s build's Paste from the context menu hands the clipboard to an editor that stays, and to none that went", async (build) => {
  for (const unmounted of [false, true]) {
    const { app, pasted } = pasteTarget(unmounted)
    await menuPaste(build, async () => CLIPBOARD)([], {}, null, app)
    expect(pasted, `unmounted: ${unmounted}`).toEqual(unmounted ? [] : [{ types: CLIPBOARD }])
  }
})

test.each(BUILDS)("the %s build's Paste from the context menu reports a failed read over the editor's state as it is once the report lands", async (build) => {
  const returned = { gridModeEnabled: false, zenModeEnabled: true, viewModeEnabled: false }
  const { app } = pasteTarget(false, returned)
  const logged = spyOn(console, "error").mockImplementation(() => {})
  const result = await menuPaste(build, async () => Promise.reject(new Error(READ_FAILED)))([], { ...returned, zenModeEnabled: false }, null, app)
  logged.mockRestore()
  const landed: Record<string, unknown> = { ...returned, gridModeEnabled: true }
  expect({ ...landed, ...result.appState }, "the editor puts a reported state over its own").toEqual({ ...landed, errorMessage: READ_FAILED })
})

/** How each build's context menu reads an item's label, once locked down. */
const MENU_CAPTION: Record<Build, string> = { dev: `let label = item.${CAPTION} ?? "";`, prod: `p=l.${CAPTION}??"";` }
const WITH_OFFER = "const __caudraWithOffer = "
const OFFER_LABEL = "Offer the selection"
const ELEMENT_ITEMS = ["copy", "separator", "paste"]

type MenuItem = { name: string; [CAPTION]?: string; predicate: (elements: unknown[], appState: unknown) => boolean; perform: (elements: unknown[], appState: unknown) => unknown }
type Offer = { label: string; take: (ids: string[]) => void }

/** The locked-down `build`'s context menu items for a click on `type`, from an editor offering `offer`. */
function offeredItems(build: Build, type: string, offer: Offer | undefined): readonly (MenuItem | string)[] {
  const locked = lockedDown(entry(build), build)
  const start = locked.indexOf(WITH_OFFER) + WITH_OFFER.length
  const withOffer = new Function(`return ${locked.slice(start, locked.indexOf("\n};\n", start) + 2)}`)()
  return withOffer({ selectionOffer: offer }, type, ELEMENT_ITEMS)
}

test.each(BUILDS)("the %s build offers the selection first in the context menu of selected elements, and only there", (build) => {
  const locked = lockedDown(entry(build), build)
  expect(locked).toContain(`${OFFER_SELECTION}:`)
  expect(locked).toContain(MENU_CAPTION[build])
  const taken: string[][] = []
  const offer = { label: OFFER_LABEL, take: (ids: string[]) => void taken.push(ids) }
  expect(offeredItems(build, "canvas", offer)).toEqual(ELEMENT_ITEMS)
  expect(offeredItems(build, "element", undefined)).toEqual(ELEMENT_ITEMS)
  const [offered, ...rest] = offeredItems(build, "element", offer) as [MenuItem, ...string[]]
  expect(rest).toEqual(["separator", ...ELEMENT_ITEMS])
  expect({ name: offered.name, caption: offered[CAPTION] }).toEqual({ name: OFFERED_ITEM, caption: OFFER_LABEL })
  expect(offered.predicate([], { selectedElementIds: { box: false } })).toBe(false)
  const selection = { selectedElementIds: { box: true, note: true, gone: false } }
  expect(offered.predicate([], selection)).toBe(true)
  expect(offered.perform([], selection), "the offer changes nothing in the editor").toBe(false)
  expect(taken).toEqual([["box", "note"]])
})

type Changes = Record<string, object>
type Step = { elements: { added: Changes; removed: Changes; updated: Changes; isEmpty: () => boolean } }
type History = { undoStack: Step[]; redoStack: Step[]; isUndoStackEmpty: boolean; isRedoStackEmpty: boolean; onHistoryChangedEmitter: { trigger: (event: object) => void } }

/** An undo or redo step that adds the elements `added` and changes the elements `updated`. */
function step(added: readonly string[], updated: readonly string[]): Step {
  const changes = (ids: readonly string[]) => Object.fromEntries(ids.map((id) => [id, {}]))
  const elements = { added: changes(added), removed: {}, updated: changes(updated), isEmpty: () => [elements.added, elements.removed, elements.updated].every((found) => Object.keys(found).length === 0) }
  return { elements }
}

const stepIds = ({ elements }: Step) => [...Object.keys(elements.added), ...Object.keys(elements.updated)]

test.each(BUILDS)("the %s build takes elements out of each undo and redo step, and drops each step left changing no element", (build) => {
  const locked = lockedDown(entry(build), build)
  expect(locked).toContain(`${FORGET_HISTORY}:`)
  const start = locked.indexOf(`const ${FORGOTTEN} = `) + `const ${FORGOTTEN} = `.length
  const forget = new Function(`return ${locked.slice(start, locked.indexOf("\n};\n", start) + 2)}`)() as (history: History, ids: ReadonlySet<string>) => void
  const told: object[] = []
  const history: History = {
    undoStack: [step([], []), step([], ["box"]), step(["mine"], ["box", "note"])],
    redoStack: [step([], ["note"])],
    get isUndoStackEmpty() {
      return this.undoStack.length === 0
    },
    get isRedoStackEmpty() {
      return this.redoStack.length === 0
    },
    onHistoryChangedEmitter: { trigger: (event) => void told.push(event) },
  }

  forget(history, new Set(["box", "note"]))
  expect([history.undoStack.map(stepIds), history.redoStack]).toEqual([[[], ["mine"]], []])
  expect(told).toEqual([{ isUndoStackEmpty: false, isRedoStackEmpty: true }])
})

test.each([
  ["/web/node_modules/@excalidraw/excalidraw/dist/prod/index.js", "prod"],
  ["/web/node_modules/@excalidraw/excalidraw/dist/dev/index.js?v=1a2b", "dev"],
  ["/web/node_modules/@excalidraw/excalidraw/dist/prod/chunk-QGKI6IJO.js", null],
  ["/web/src/media/drawing-editor.tsx", null],
])("%s is the entry of the %s build", (id, build) => {
  expect(excalidrawBuild(id)).toBe(build as Build | null)
})

/** Where each build's file picker runs, in which module, and what its code names. */
const FILE_OPEN: Record<Build, { module: string; body: readonly [string, string]; param: string; names: readonly string[] }> = {
  dev: { module: "chunk-KIKYBMIR.js", body: ["var fileOpen = async (opts) => {", "\n};\nvar fileSave"], param: "opts", names: ["_fileOpen", "MIME_TYPES", "normalizeFile"] },
  prod: { module: "chunk-QGKI6IJO.js", body: ["var HU=async e=>{", "},rU="], param: "e", names: ["gi", "mi", "ne"] },
}
const PICKED_FILE = "picked.png"
const PICKER_CANCELLED = "AbortError"

/** The `build`'s file picker as the lockdown leaves it, opening the browser's picker with `open` and
 * reading each picked file's type with `read`. */
function fileOpen(build: Build, open: () => Promise<unknown>, read: (file: unknown) => unknown): (opts: { multiple: boolean; picked: () => void }) => Promise<unknown> {
  const { module, body: [before, after], param, names } = FILE_OPEN[build]
  const id = `${PACKAGE}/${build}/${module}`
  const edited = excalidrawLockdown().transform(readFileSync(id, "utf8"), id) ?? ""
  const start = edited.indexOf(before) + before.length
  return new Function(...names, `return async (${param}) => {${edited.slice(start, edited.indexOf(after, start))}}`)(open, {}, read)
}

test.each(BUILDS)("the %s build's file picker tells the image tool once the person picked files, before it reads their type, and not when they cancel", async (build) => {
  const told: string[] = []
  const picked = () => void told.push("picked")
  const read = (file: unknown) => (told.push("read"), file)
  expect(await fileOpen(build, async () => [PICKED_FILE], read)({ multiple: true, picked })).toEqual([PICKED_FILE])
  expect(told).toEqual(["picked", "read"])
  told.length = 0
  await expect(fileOpen(build, async () => Promise.reject(new DOMException("", PICKER_CANCELLED)), read)({ multiple: true, picked })).rejects.toThrow()
  expect(told).toEqual([])
})

const LOCKED_ENTRY = `${PACKAGE}/prod/index.js`
/** Where a later version might put the entry, which the lockdown does not recognise. */
const MOVED_ENTRY = `${PACKAGE}/prod/index.mjs`
const PICKER = `${PACKAGE}/prod/${FILE_OPEN.prod.module}`

/** What the plugin, `required` or not, says of a bundle of the modules `bundled`, of which it
 * transformed `transformed`, each holding the code of the pinned prod entry but the file picker's. */
function bundleErrors(required: boolean, transformed: readonly string[], bundled: readonly string[]): string[] {
  const plugin = excalidrawLockdown({ required })
  for (const id of transformed) plugin.transform(id === PICKER ? readFileSync(PICKER, "utf8") : entry("prod"), id)
  const errors: string[] = []
  plugin.generateBundle.call({ error: (message: string) => void errors.push(message) }, {}, { "index.js": { type: "chunk", moduleIds: bundled } })
  return errors
}

test.each<[string, string[], string[], boolean, string | null]>([
  ["a build that locked the entry down", [LOCKED_ENTRY, PICKER], [LOCKED_ENTRY, PICKER], true, null],
  ["a build whose bundle took no file picker it recognised", [LOCKED_ENTRY], [LOCKED_ENTRY], true, NEVER_PICKED],
  ["a build whose bundle took no entry it recognised", [MOVED_ENTRY], [MOVED_ENTRY], true, NEVER_LOCKED],
  ["a build whose bundle left out the entry it locked", [LOCKED_ENTRY], [], true, NEVER_LOCKED],
  ["a build whose bundle took the entry it locked beside one it did not lock", [LOCKED_ENTRY, MOVED_ENTRY], [LOCKED_ENTRY, MOVED_ENTRY], true, UNLOCKED_ENTRY],
  ["the dev server's prebundle, which may take the entry later", [], [], false, null],
])("%s passes or fails as it should", (_, transformed, bundled, required, failure) => {
  expect(bundleErrors(required, transformed, bundled)).toEqual(failure === null ? [] : [failure])
})

/** Every script file under `folder`. */
function scripts(folder: string): string[] {
  return readdirSync(folder, { recursive: true, encoding: "utf8" }).filter((name) => name.endsWith(".js")).map((name) => join(folder, name))
}

test.each(BUILDS)("a build that bundles every script of the pinned %s build passes", (build) => {
  const plugin = excalidrawLockdown({ required: true })
  const bundled = scripts(`${PACKAGE}/${build}`)
  for (const id of bundled) plugin.transform(readFileSync(id, "utf8"), id)
  const errors: string[] = []
  plugin.generateBundle.call({ error: (message: string) => void errors.push(message) }, {}, { "index.js": { type: "chunk", moduleIds: bundled } })
  expect(errors).toEqual([])
})
