import { expect, test } from "bun:test"

import { droppedItems, fromDrop, fromFiles, inside, relativeTo } from "./items"

/** A dropped file entry. */
const fileEntry = (name: string) => ({ name, isFile: true, isDirectory: false, file: (done: (file: File) => void) => done(new File([name], name)) })

/** A dropped folder entry whose reader hands out `batches` one per read, as browsers do past 100 entries. */
const folderEntry = (name: string, ...batches: unknown[][]) => ({
  name, isFile: false, isDirectory: true,
  createReader: () => {
    const left = [...batches]
    return { readEntries: (done: (entries: unknown[]) => void) => done(left.shift() ?? []) }
  },
})

const dropOf = (...entries: unknown[]) => ({ items: entries.map(entry => ({ kind: "file", webkitGetAsEntry: () => entry })), files: [] }) as unknown as DataTransfer

test("picked files land in the folder, under the folder they were picked in when a folder was picked", () => {
  const loose = new File(["a"], "a.txt")
  const inFolder = new File(["b"], "b.txt")
  Object.defineProperty(inFolder, "webkitRelativePath", { value: "picked/deep/b.txt" })
  expect(fromFiles("src", [loose, inFolder]).files.map(item => item.path)).toEqual(["src/a.txt", "src/picked/deep/b.txt"])
  expect(fromFiles("", [loose]).files.map(item => item.path)).toEqual(["a.txt"])
})

test("a drop reads every batch of its folders, and keeps the empty ones", async () => {
  const drop = dropOf(
    fileEntry("top.txt"),
    folderEntry("assets", [fileEntry("one.png")], [fileEntry("two.png"), folderEntry("empty")]),
  )
  const set = await fromDrop("src", drop)
  expect(set.files.map(item => item.path)).toEqual(["src/assets/one.png", "src/assets/two.png", "src/top.txt"])
  expect(set.folders).toEqual(["src/assets/empty"])
})

test.each<[string, string, string]>([
  ["/repo", "/repo", ""],
  ["/repo", "/repo/src/app", "src/app"],
  ["/repo/", "/repo/src", "src"],
])("%s holds %s at %p", (root, directory, path) => {
  expect(relativeTo(root, directory)).toBe(path)
})

test("a set moved inside a folder keeps its files and empty folders under it", () => {
  const file = new File(["a"], "a.txt")
  expect(inside("up", { files: [{ path: "docs/a.txt", file }], folders: ["empty"] })).toEqual({ files: [{ path: "up/docs/a.txt", file }], folders: ["up/empty"] })
  expect(inside("", { files: [{ path: "a.txt", file }], folders: [] }).files[0]!.path).toBe("a.txt")
})

test.each<[string, string[], string[]]>([
  ["up", ["up/a.txt", "up/docs/x.md", "up/docs/y.md", "up/b.txt"], ["up/a.txt", "up/docs", "up/b.txt"]],
  ["", ["docs/x.md", "a.txt"], ["docs", "a.txt"]],
])("what was dropped in %p names each file and folder at its top once", (folder, paths, items) => {
  expect(droppedItems(folder, paths)).toEqual(items)
})
