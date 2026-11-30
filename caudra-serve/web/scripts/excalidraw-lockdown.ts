/** The pinned Excalidraw's actions that open, save, or export a drawing, or reach a library, which
 * no prop turns off everywhere: the keyboard and the text editor run some of them directly, and the
 * context menu offers the clipboard exports whatever the props say. Each stays registered under its
 * name, so code that runs it directly finds it, but never runs, matches no key, and shows nowhere. */
export const LOCKED_ACTIONS = ["saveToActiveFile", "saveFileToDisk", "loadScene", "copyAsPng", "copyAsSvg", "addToLibrary"]
/** What the editor names on `window` to give a link element the URL its anchor opens, or none. */
export const LINK_HREF = "EXCALIDRAW_LINK_HREF"
/** What the drawing editor calls on the package's API to put image files into the drawing as images,
 * and only as images. */
export const INSERT_IMAGES = "insertImages"
/** What the drawing editor calls on the package's API to hear of each paste, each pick from the image
 * tool, and each insert of image files, from any tool or drop, as it starts: the promise of the
 * paste, the pick, or the insert. */
export const WATCH_INSERTS = "watchInserts"
/** The method the lockdown adds to the editor's API that offers what is selected through the context
 * menu, as `{ label, take }`, or offers nothing again with null. */
export const OFFER_SELECTION = "offerSelection"
/** The method the lockdown adds to the editor's API that takes the elements whose ids it is handed
 * out of every undo and redo step, and drops each step that then changes no element. */
export const FORGET_HISTORY = "forgetHistoryOf"
/** What the prelude names the function behind `FORGET_HISTORY`, which takes the editor's history. */
export const FORGOTTEN = "__caudraForget"
/** The name of the context menu's item that hands the selection's ids to the offer's `take`. */
export const OFFERED_ITEM = "offeredSelection"
/** The field of a context menu item that holds its label as shown, which no translation names. */
export const CAPTION = "__caudraCaption"
const SELECTION_OFFER = "selectionOffer"
const WITH_OFFER = "__caudraWithOffer"
const UNOFFERED_ITEMS = "getContextMenuItemsUnoffered"
const UNWATCHED_INSERT = "insertImagesUnwatched"
const INSERT_WATCHER = "insertWatcher"
const WATCHED_PASTE = "__caudraWatchedPaste"
const WATCHED = "__caudraWatched"
const UNWATCHED_MENU_PASTE = "pasteUnwatched"
const UNWATCHED_PICK = "pickImagesUnwatched"
const PICKING = "__caudraPicking"
const PICKED = "picked"
const MENU_PASTES = "__caudraMenuPastes"
const FROM_MENU = "__caudraFromMenu"
/** The most CSS pixels the previews of a pasted spreadsheet show tall, as the package's styles size
 * them, which `drawing-editor.css` holds to on the canvases the lockdown draws them on. */
export const PREVIEW_PIXELS = 144
const PREVIEW_SCALE = "__caudraPreviewScale"
/** The height the editor last showed at, which a hidden editor's zero height leaves alone. */
export const SHOWN_HEIGHT = "__caudraShownHeight"
const IMAGE_HEIGHT = "__caudraHeight"
const PACKAGE_ENTRY = /[\\/]@excalidraw[\\/]excalidraw[\\/]dist[\\/](dev|prod)[\\/]index\.js$/
const EXCALIDRAW_MODULE = /[\\/]@excalidraw[\\/]/
const LOCK = "__caudraLocked"
export const NEVER_LOCKED = "The build bundled no entry of the pinned Excalidraw that the lockdown recognises, so it would ship the package unlocked"
export const UNLOCKED_ENTRY = "The build bundled code of the pinned Excalidraw that the lockdown did not lock, beside the entry it locked, so it would ship the package unlocked"
export const NEVER_PICKED = "The build bundled no file picker of the pinned Excalidraw that the lockdown recognises, so the image tool would never report the files a person picks"
const PRELUDE = `const ${LOCK} = (action) => {
  if (!${JSON.stringify(LOCKED_ACTIONS)}.includes(action.name)) return action;
  const { PanelComponent, ...locked } = action;
  return { ...locked, perform: () => false, keyTest: () => false, predicate: () => false };
};
const ${WATCHED_PASTE} = (clipboard, batched, paste) => batched((event) => {
  clipboard.app.${INSERT_WATCHER}?.(paste(event));
});
const ${WATCHED} = (app, started) => (app.${INSERT_WATCHER}?.(started), started);
const ${PICKING} = (app, pick) => {
  const picking = pick(() => ${WATCHED}(app, picking));
  return picking;
};
const ${MENU_PASTES} = new WeakSet();
const ${FROM_MENU} = (event) => (${MENU_PASTES}.add(event), event);
const ${PREVIEW_SCALE} = (node) => (width, height) => Math.min(
  1,
  (${PREVIEW_PIXELS} * window.devicePixelRatio) / height,
  ((node.clientWidth || ${PREVIEW_PIXELS}) * window.devicePixelRatio) / width
);
const ${WITH_OFFER} = (app, type, items) => {
  const offer = app.${SELECTION_OFFER};
  if (type === "canvas" || !offer) return items;
  const selected = (appState) => Object.keys(appState.selectedElementIds).filter((id) => appState.selectedElementIds[id]);
  const offered = {
    name: ${JSON.stringify(OFFERED_ITEM)},
    ${CAPTION}: offer.label,
    predicate: (elements, appState) => selected(appState).length > 0,
    perform: (elements, appState) => (offer.take(selected(appState)), false),
  };
  return [offered, "separator", ...items];
};
const ${FORGOTTEN} = (history, ids) => {
  for (const stack of [history.undoStack, history.redoStack]) {
    const kept = stack.filter(({ elements }) => {
      if (elements.isEmpty()) return true;
      for (const changes of [elements.added, elements.removed, elements.updated]) for (const id of ids) delete changes[id];
      return !elements.isEmpty();
    });
    stack.splice(0, stack.length, ...kept);
  }
  history.onHistoryChangedEmitter.trigger({ isUndoStackEmpty: history.isUndoStackEmpty, isRedoStackEmpty: history.isRedoStackEmpty });
};
`

/** The modes of the editor `app` as it holds them now, which it turns off when a state an action
 * reports leaves them out. */
const KEPT_MODES = (app: string) => `zenModeEnabled: ${app}.state.zenModeEnabled, viewModeEnabled: ${app}.state.viewModeEnabled, `

export type Build = "dev" | "prod"
type Edit = { what: string } & Record<Build, readonly [string, string]>
export const BUILDS: readonly Build[] = ["dev", "prod"]

/** Each edit, as the development and the production build of the pin spell it. */
const EDITS: readonly Edit[] = [
  {
    what: "registers each action through the lock",
    dev: ["var register = (action) => {\n  actions = actions.concat(action);", `var register = (action) => {\n  action = ${LOCK}(action);\n  actions = actions.concat(action);`],
    prod: ["G=t=>(Lm=Lm.concat(t),t)", `G=t=>(t=${LOCK}(t),Lm=Lm.concat(t),t)`],
  },
  {
    what: "drops the Library tab from the default sidebar's header",
    dev: ["/* @__PURE__ */ jsx122(Sidebar.TabTrigger, { tab: LIBRARY_SIDEBAR_TAB2, children: LibraryIcon }),", ""],
    prod: ["ho(Hn.TabTrigger,{tab:L3,children:gm}),", ""],
  },
  {
    what: "drops the Library from the default sidebar",
    dev: ["/* @__PURE__ */ jsx122(Sidebar.Tab, { tab: LIBRARY_SIDEBAR_TAB2, children: /* @__PURE__ */ jsx122(LibraryMenu, {}) }),", ""],
    prod: ["ho(Hn.Tab,{tab:L3,children:ho(Ck,{})}),", ""],
  },
  {
    what: "leaves the Help dialog's links to the web out of its header",
    dev: ['        /* @__PURE__ */ jsx154(Header, {}),\n', ""],
    prod: ['className:"HelpDialog",children:[X(Tne,{}),', 'className:"HelpDialog",children:['],
  },
  {
    what: "draws a pasted spreadsheet's chart previews on a canvas, without the inline styles of an SVG, no larger than it shows",
    dev: [
      '      svg = await exportScene({\n        type: "svg",\n        data: {\n          elements,\n          files: null\n        },\n        config: {\n',
      `      svg = await exportScene({\n        type: "canvas",\n        data: {\n          elements,\n          files: null\n        },\n        config: {\n          scale: ${PREVIEW_SCALE}(previewNode),\n`,
    ],
    prod: ['l=await Rt({type:"svg",data:{elements:s,files:null},config:{', `l=await Rt({type:"canvas",data:{elements:s,files:null},config:{scale:${PREVIEW_SCALE}(c),`],
  },
  {
    what: "draws a pasted spreadsheet's Plain text preview on a canvas, without the inline styles of an SVG, no larger than it shows",
    dev: [
      'const svg = await exportScene({\n        type: "svg",\n        data: {\n          elements: [textElement],\n          files: null\n        },\n        config: {\n',
      `const svg = await exportScene({\n        type: "canvas",\n        data: {\n          elements: [textElement],\n          files: null\n        },\n        config: {\n          scale: ${PREVIEW_SCALE}(previewNode),\n`,
    ],
    prod: ['let a=await Rt({type:"svg",data:{elements:[r],files:null},config:{', `let a=await Rt({type:"canvas",data:{elements:[r],files:null},config:{scale:${PREVIEW_SCALE}(i),`],
  },
  {
    what: "never opens files the operating system launches the page with",
    dev: ['if ("launchQueue" in this.ownerWindow && "LaunchParams" in this.ownerWindow) {', "if (false) {"],
    prod: ['"launchQueue"in this.ownerWindow&&"LaunchParams"in this.ownerWindow&&this.ownerWindow.launchQueue.setConsumer(', "!1&&this.ownerWindow.launchQueue.setConsumer("],
  },
  {
    what: "gives a link's anchor only the URL the editor approves",
    dev: ['href: normalizeLink(element.link || ""),', `href: window.${LINK_HREF}?.(element.link || ""),`],
    prod: ['ss("a",{href:xb(t.link||""),', `ss("a",{href:window.${LINK_HREF}?.(t.link||""),`],
  },
  {
    what: "lets the editor insert image files as images, hear of each paste and insert, offer what is selected through the context menu, and take elements out of its undo and redo",
    dev: [
      "addFiles: this.addFiles,",
      `addFiles: this.addFiles,\n      ${INSERT_IMAGES}: this.insertImages,\n      ${WATCH_INSERTS}: (watch) => {\n        this.${INSERT_WATCHER} = watch;\n      },\n      ${OFFER_SELECTION}: (offer) => {\n        this.${SELECTION_OFFER} = offer;\n      },\n      ${FORGET_HISTORY}: (ids) => ${FORGOTTEN}(this.history, ids),`,
    ],
    prod: ["addFiles:this.addFiles,", `addFiles:this.addFiles,${INSERT_IMAGES}:this.insertImages,${WATCH_INSERTS}:t=>{this.${INSERT_WATCHER}=t},${OFFER_SELECTION}:t=>{this.${SELECTION_OFFER}=t},${FORGET_HISTORY}:t=>${FORGOTTEN}(this.history,t),`],
  },
  {
    what: "puts the editor's offer first in the context menu of selected elements",
    dev: [
      '__publicField(this, "getContextMenuItems", (type) => {\n      const options = [];',
      `__publicField(this, "getContextMenuItems", (type) => ${WITH_OFFER}(this, type, this.${UNOFFERED_ITEMS}(type)));\n    __publicField(this, "${UNOFFERED_ITEMS}", (type) => {\n      const options = [];`,
    ],
    prod: ['y(this,"getContextMenuItems",n=>{let o=[]', `y(this,"getContextMenuItems",n=>${WITH_OFFER}(this,n,this.${UNOFFERED_ITEMS}(n)));y(this,"${UNOFFERED_ITEMS}",n=>{let o=[]`],
  },
  {
    what: "shows a context menu item's own caption, which no translation names, in place of its label",
    dev: [
      'const actionName = item.name;\n              let label = "";\n              if (item.label) {',
      `const actionName = item.name;\n              let label = item.${CAPTION} ?? "";\n              if (!item.${CAPTION} && item.label) {`,
    ],
    prod: ['let d=l.name,p="";return l.label&&(', `let d=l.name,p=l.${CAPTION}??"";return!l.${CAPTION}&&l.label&&(`],
  },
  {
    what: "reports each paste as it starts, before it reads the clipboard",
    dev: ['__publicField(this, "pasteFromClipboard", withBatchedUpdates(\n', `__publicField(this, "pasteFromClipboard", ${WATCHED_PASTE}(this, withBatchedUpdates,\n`],
    prod: ['y(this,"pasteFromClipboard",Ge(', `y(this,"pasteFromClipboard",${WATCHED_PASTE}(this,Ge,`],
  },
  {
    what: "reports each pick of image files from the image tool once the person picked them, through the files it inserts",
    dev: [
      '__publicField(this, "onImageToolbarButtonClick", async () => {',
      `__publicField(this, "onImageToolbarButtonClick", () => ${PICKING}(this, (${PICKED}) => this.${UNWATCHED_PICK}(${PICKED})));\n    __publicField(this, "${UNWATCHED_PICK}", async (${PICKED}) => {`,
    ],
    prod: ['y(this,"onImageToolbarButtonClick",async()=>{', `y(this,"onImageToolbarButtonClick",()=>${PICKING}(this,${PICKED}=>this.${UNWATCHED_PICK}(${PICKED})));y(this,"${UNWATCHED_PICK}",async ${PICKED}=>{`],
  },
  {
    what: "asks the file picker to tell the image tool when the person picked files",
    dev: ["extensions: Object.keys(\n            IMAGE_MIME_TYPES2\n          ),\n          multiple: true\n        });", `extensions: Object.keys(\n            IMAGE_MIME_TYPES2\n          ),\n          multiple: true,\n          ${PICKED}\n        });`],
    prod: ['description:"Image",extensions:Object.keys(oie),multiple:!0}', `description:"Image",extensions:Object.keys(oie),multiple:!0,${PICKED}}`],
  },
  {
    what: "reports each paste the context menu starts as it starts, before it reads the clipboard",
    dev: [
      'var actionPaste = register({\n  name: "paste",\n  label: "labels.paste",\n  trackEvent: { category: "element" },\n  perform: async (elements, appState, data, app) => {',
      `var actionPaste = register({\n  name: "paste",\n  label: "labels.paste",\n  trackEvent: { category: "element" },\n  perform: (elements, appState, data, app) => ${WATCHED}(app, actionPaste.${UNWATCHED_MENU_PASTE}(elements, appState, data, app)),\n  ${UNWATCHED_MENU_PASTE}: async (elements, appState, data, app) => {`,
    ],
    prod: [
      'rb=G({name:"paste",label:"labels.paste",trackEvent:{category:"element"},perform:async(t,e,n,o)=>{',
      `rb=G({name:"paste",label:"labels.paste",trackEvent:{category:"element"},perform:(t,e,n,o)=>${WATCHED}(o,rb.${UNWATCHED_MENU_PASTE}(t,e,n,o)),${UNWATCHED_MENU_PASTE}:async(t,e,n,o)=>{`,
    ],
  },
  {
    what: "hands on the paste the context menu read from the clipboard as one it chose, unless the editor went meanwhile, and reports one that failed with its error and the modes the editor holds then, which it puts over its state as it is once the report lands, not as it was when chosen",
    dev: [
      "      console.error(`actionPaste ${error.name}: ${error.message}`);\n      if (isFirefox2) {\n        return {\n          captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n          appState: {\n            ...appState,\n            errorMessage: t(\"hints.firefox_clipboard_write\")\n          }\n        };\n      }\n      return {\n        captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n        appState: {\n          ...appState,\n          errorMessage: t(\"errors.asyncPasteFailedOnRead\")\n        }\n      };\n    }\n    try {\n      app.clipboard.pasteFromClipboard(createPasteEvent({ types }));\n    } catch (error) {\n      console.error(error);\n      return {\n        captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n        appState: {\n          ...appState,\n          errorMessage: t(\"errors.asyncPasteFailedOnParse\")",
      `      console.error(\`actionPaste \${error.name}: \${error.message}\`);\n      if (isFirefox2) {\n        return {\n          captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n          appState: {\n            ${KEPT_MODES("app")}errorMessage: t("hints.firefox_clipboard_write")\n          }\n        };\n      }\n      return {\n        captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n        appState: {\n          ${KEPT_MODES("app")}errorMessage: t("errors.asyncPasteFailedOnRead")\n        }\n      };\n    }\n    try {\n      app.unmounted || app.clipboard.pasteFromClipboard(${FROM_MENU}(createPasteEvent({ types })));\n    } catch (error) {\n      console.error(error);\n      return {\n        captureUpdate: CaptureUpdateAction18.EVENTUALLY,\n        appState: {\n          ${KEPT_MODES("app")}errorMessage: t("errors.asyncPasteFailedOnParse")`,
    ],
    prod: [
      "console.error(`actionPaste ${i.name}: ${i.message}`),Iz?{captureUpdate:xn.EVENTUALLY,appState:{...e,errorMessage:h(\"hints.firefox_clipboard_write\")}}:{captureUpdate:xn.EVENTUALLY,appState:{...e,errorMessage:h(\"errors.asyncPasteFailedOnRead\")}})}try{o.clipboard.pasteFromClipboard(k0({types:r}))}catch(i){return console.error(i),{captureUpdate:xn.EVENTUALLY,appState:{...e,errorMessage:h(\"errors.asyncPasteFailedOnParse\")}",
      `console.error(\`actionPaste \${i.name}: \${i.message}\`),Iz?{captureUpdate:xn.EVENTUALLY,appState:{${KEPT_MODES("o")}errorMessage:h("hints.firefox_clipboard_write")}}:{captureUpdate:xn.EVENTUALLY,appState:{${KEPT_MODES("o")}errorMessage:h("errors.asyncPasteFailedOnRead")}})}try{o.unmounted||o.clipboard.pasteFromClipboard(${FROM_MENU}(k0({types:r})))}catch(i){return console.error(i),{captureUpdate:xn.EVENTUALLY,appState:{${KEPT_MODES("o")}errorMessage:h("errors.asyncPasteFailedOnParse")}`,
    ],
  },
  {
    what: "puts a paste the context menu chose into the editor, though focus or the pointer left it while it read the clipboard",
    dev: [
      "if (event && !isExcalidrawActive) {\n          return;\n        }\n        const elementUnderCursor = this.app.ownerDocument.elementFromPoint(\n          this.app.viewport.lastPosition.x,\n          this.app.viewport.lastPosition.y\n        );\n        if (event && (!(",
      `if (event && !${MENU_PASTES}.has(event) && !isExcalidrawActive) {\n          return;\n        }\n        const elementUnderCursor = this.app.ownerDocument.elementFromPoint(\n          this.app.viewport.lastPosition.x,\n          this.app.viewport.lastPosition.y\n        );\n        if (event && !${MENU_PASTES}.has(event) && (!(`,
    ],
    prod: [
      "if(e&&!r)return;let i=this.app.ownerDocument.elementFromPoint(this.app.viewport.lastPosition.x,this.app.viewport.lastPosition.y);if(e&&(!(",
      `if(e&&!${MENU_PASTES}.has(e)&&!r)return;let i=this.app.ownerDocument.elementFromPoint(this.app.viewport.lastPosition.x,this.app.viewport.lastPosition.y);if(e&&!${MENU_PASTES}.has(e)&&(!(`,
    ],
  },
  {
    what: "inserts image files through one method that reports each insert",
    dev: [
      '__publicField(this, "insertImages", async (imageFiles, sceneX, sceneY) => {',
      `__publicField(this, "insertImages", (...inserted) => {\n      const inserting = this.${UNWATCHED_INSERT}(...inserted);\n      this.${INSERT_WATCHER}?.(inserting);\n      return inserting;\n    });\n    __publicField(this, "${UNWATCHED_INSERT}", async (imageFiles, sceneX, sceneY) => {`,
    ],
    prod: ['y(this,"insertImages",async(n,o,r)=>{', `y(this,"insertImages",(...n)=>{let o=this.${UNWATCHED_INSERT}(...n);return this.${INSERT_WATCHER}?.(o),o});y(this,"${UNWATCHED_INSERT}",async(n,o,r)=>{`],
  },
  {
    what: "keeps the last height the editor showed at",
    dev: [
      "        } = excalidrawContainer.getBoundingClientRect();\n        const {\n          width: currentWidth,",
      `        } = excalidrawContainer.getBoundingClientRect();\n        if (height > 0) this.${SHOWN_HEIGHT} = height;\n        const {\n          width: currentWidth,`,
    ],
    prod: ["top:s}=o.getBoundingClientRect(),{width:l,height:c,offsetTop:d,offsetLeft:p}=this.state;", `top:s}=o.getBoundingClientRect(),{width:l,height:c,offsetTop:d,offsetLeft:p}=this.state;i>0&&(this.${SHOWN_HEIGHT}=i);`],
  },
  {
    what: "sizes an image that goes in while the editor is hidden by the height it last showed at, or else by the image's own, never to nothing",
    dev: [
      '__publicField(this, "getImageNaturalDimensions", (imageElement, imageHTML) => {\n      const minHeight = Math.max(this.state.height - 120, 160);\n      const maxHeight = Math.min(\n        minHeight,\n        Math.floor(this.state.height * 0.5) / this.state.zoom.value\n      );',
      `__publicField(this, "getImageNaturalDimensions", (imageElement, imageHTML) => {\n      const ${IMAGE_HEIGHT} = this.state.height || this.${SHOWN_HEIGHT};\n      const minHeight = Math.max(${IMAGE_HEIGHT} - 120, 160);\n      const maxHeight = ${IMAGE_HEIGHT} ? Math.min(\n        minHeight,\n        Math.floor(${IMAGE_HEIGHT} * 0.5) / this.state.zoom.value\n      ) : imageHTML.naturalHeight;`,
    ],
    prod: [
      'y(this,"getImageNaturalDimensions",(n,o)=>{let r=Math.max(this.state.height-120,160),i=Math.min(r,Math.floor(this.state.height*.5)/this.state.zoom.value),',
      `y(this,"getImageNaturalDimensions",(n,o)=>{let ${IMAGE_HEIGHT}=this.state.height||this.${SHOWN_HEIGHT},r=Math.max(${IMAGE_HEIGHT}-120,160),i=${IMAGE_HEIGHT}?Math.min(r,Math.floor(${IMAGE_HEIGHT}*.5)/this.state.zoom.value):o.naturalHeight,`,
    ],
  },
]

/** The edit of the module of the pinned Excalidraw that opens its file picker, which no entry holds. */
const PICKER_EDIT: Edit = {
  what: "tells whoever opened the file picker when the person picked files, before it reads what type they are",
  dev: [
    "  const files = await _fileOpen({\n    description: opts.description,\n    extensions,\n    mimeTypes,\n    multiple: opts.multiple ?? false\n  });\n",
    `  const files = await _fileOpen({\n    description: opts.description,\n    extensions,\n    mimeTypes,\n    multiple: opts.multiple ?? false\n  });\n  opts.${PICKED}?.();\n`,
  ],
  prod: ["U=await gi({description:e.description,extensions:t,mimeTypes:r,multiple:e.multiple??!1});", `U=await gi({description:e.description,extensions:t,mimeTypes:r,multiple:e.multiple??!1});e.${PICKED}?.();`],
}

/** The text of the pinned Excalidraw that an edit changes, in either build. */
const UNLOCKED_CODE = EDITS.flatMap(({ dev, prod }) => [dev[0], prod[0]])

type Bundle = Record<string, { type: "chunk"; moduleIds: readonly string[] } | { type: "asset" }>

/** The plugin that locks the pinned Excalidraw down as `lockedDown` says, and makes `PICKER_EDIT` in
 * the module that opens the file picker. A `required` one fails the build whose bundle took no entry
 * it locked down or no file picker it edited, or took a module of the package holding code an edit
 * changes that it did not lock, as when the package's entry moved where `excalidrawBuild` does
 * not look, so the build never ships the package unlocked.
 *
 * It flags only a module under an `@excalidraw/` path that holds, word for word, code one of `EDITS`
 * changes. A module that does what an edit locks with code spelled otherwise, or from a path outside
 * `@excalidraw/`, passes unflagged while the entry still holds every edit's code. Changing the pin
 * means checking that no other module the bundle takes does what an edit locks. */
export function excalidrawLockdown({ required = false } = {}) {
  const locked = new Set<string>()
  const unlocked = new Set<string>()
  const pickers = new Set<string>()
  return {
    name: "excalidraw-lockdown",
    transform(code: string, id: string) {
      const build = excalidrawBuild(id)
      if (build !== null) {
        locked.add(id)
        return lockedDown(code, build)
      }
      if (!EXCALIDRAW_MODULE.test(id)) return null
      const picker = BUILDS.find((candidate) => code.includes(PICKER_EDIT[candidate][0]))
      if (picker !== undefined) {
        pickers.add(id)
        return edited(code, PICKER_EDIT, picker)
      }
      if (UNLOCKED_CODE.some((found) => code.includes(found))) unlocked.add(id)
      return null
    },
    generateBundle(this: { error: (message: string) => void }, _: unknown, bundle: Bundle) {
      if (!required) return
      const bundled = Object.values(bundle).flatMap((output) => (output.type === "chunk" ? output.moduleIds : []))
      if (!bundled.some((id) => locked.has(id))) this.error(NEVER_LOCKED)
      else if (bundled.some((id) => unlocked.has(id))) this.error(UNLOCKED_ENTRY)
      else if (!bundled.some((id) => pickers.has(id))) this.error(NEVER_PICKED)
    },
  }
}

/** Which build of the pinned Excalidraw the module `id` is the entry of, if it is one. */
export function excalidrawBuild(id: string): Build | null {
  return (PACKAGE_ENTRY.exec(id.split("?", 1)[0])?.[1] as Build | undefined) ?? null
}

/** The entry `code` of the pinned Excalidraw's `build`, locked down. Throws when an edit does not
 * find exactly one place to make it, as in another version, so it never ships unlocked. */
export function lockedDown(code: string, build: Build): string {
  return EDITS.reduce((locked, edit) => edited(locked, edit, build), PRELUDE + code)
}

/** `code` with `edit` made as `build` spells it, or an error when it does not find exactly one place
 * to make it. */
function edited(code: string, edit: Edit, build: Build): string {
  const [found, replaced] = edit[build]
  const at = code.indexOf(found)
  if (at < 0 || code.indexOf(found, at + 1) >= 0) throw new Error(`The pinned Excalidraw no longer ${edit.what} where the lockdown expects`)
  return code.slice(0, at) + replaced + code.slice(at + found.length)
}
