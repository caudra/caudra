import { expect, test } from "bun:test"

import { nextSearch, spacesSearch } from "#web/spaces/search"

test("the address keeps the dialog that a page can show, and the keys of other pages", () => {
  expect(spacesSearch({ edit: "nothing", undo: "4" })).toEqual({})
  expect(spacesSearch({ edit: "budget", undo: 4 })).toEqual({ edit: "budget", undo: 4 })
  expect(nextSearch({ panel: "docs", edit: "budget" }, { edit: undefined })).toEqual({ panel: "docs" })
})
