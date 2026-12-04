import { expect, test } from "bun:test"

import { linkedPlace, presentSearch, presentSearchOf, type PresentSearch } from "./link"

test.each<[Record<string, unknown>, PresentSearch]>([
  [{ present: 1, slide: 3, step: 2 }, { present: 1, slide: 3, step: 2 }],
  [{ present: true, slide: 3 }, { present: 1, slide: 3 }],
  [{ present: 1, slide: 0, step: -1 }, { present: 1 }],
  [{ present: 1, slide: 1.5, step: "2" }, { present: 1 }],
  [{ present: 1, step: 100 }, { present: 1 }],
  [{ slide: 3, step: 2 }, {}],
  [{ present: "yes", slide: 3 }, {}],
  [{ present: 1, role: "audience" }, { present: 1, role: "audience" }],
  [{ present: 1, role: "speaker" }, { present: 1 }],
  [{ role: "presenter" }, {}],
])("the address %o presents as %o", (search, parsed) => {
  expect(presentSearchOf(search)).toEqual(parsed)
})

test("an address written for a place reads back as that place, without its frame", () => {
  const search = presentSearch({ slide: 4, step: 2 })
  expect(search).toEqual({ present: 1, slide: 5, step: 2 })
  expect(linkedPlace(presentSearchOf(search))).toEqual({ id: null, slide: 4, step: 2 })
})

test("an address that presents without a slide starts at the first", () => {
  expect(linkedPlace({ present: 1 })).toEqual({ id: null, slide: 0, step: 0 })
  expect(linkedPlace({})).toBeNull()
})
