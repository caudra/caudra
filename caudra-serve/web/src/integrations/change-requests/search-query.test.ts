import { expect, test } from "bun:test"
import { MAX_SEARCH_TEXT, parseSearch, rewriteQualifier, SEARCH_QUOTE_ERROR, SEARCH_TEXT_ERROR, SEARCH_VALUES_ERROR } from "./search-query"

test("qualifiers, comma alternatives, exclusions and quoted values map to the search contract", () => {
  expect(parseSearch('fix reconnect label:bug,"needs review" -label:wontfix author:"Ada Lovelace" draft:false review:changes_requested checks:pending')).toEqual({ error: null, filters: {
    text: "fix reconnect", labels: ["bug", "needs review"], exclude_labels: ["wontfix"], author: "Ada Lovelace", draft: false, review: "changes_requested", checks: "pending",
  } })
})

test("quotes protect commas and escaped quotes while unknown and negated qualifiers remain text", () => {
  const { filters } = parseSearch('label:"one,two","say \\"hello\\"" -author:bob draft:maybe review:maybe unknown:value "label:literal"')
  expect(filters.labels[0]).toBe("one,two")
  expect(filters.text).toBe("-author:bob draft:maybe review:maybe unknown:value label:literal")
  expect(parseSearch("'two words' checks:success").filters.text).toBe("two words")
  expect(parseSearch('label:"unfinished').error).toBe(SEARCH_QUOTE_ERROR)
  expect(parseSearch("don't break the author's code").filters.text).toBe("don't break the author's code")
  expect(parseSearch("don't break the author's code").error).toBeNull()
})

test("repeated labels become one list and scalar qualifiers take the last value", () => {
  const { filters } = parseSearch("label:a,b label:b,c -label:x -label:y author:one author:two draft:true draft:false review:none checks:failure")
  expect(filters.labels).toEqual(["a", "b", "c"])
  expect(filters.exclude_labels).toEqual(["x", "y"])
  expect(filters.author).toBe("two")
  expect(filters.draft).toBe(false)
  expect(filters.review).toBe("none")
  expect(filters.checks).toBe("failure")
})

test("bounds include labels, excluded labels and the author together", () => {
  const labels = Array.from({ length: 9 }, (_, index) => `label:${index}`).join(" ")
  expect(parseSearch(`${labels} author:ada`).error).toBeNull()
  expect(parseSearch(`${labels} -label:excluded author:ada`).error).toBe(SEARCH_VALUES_ERROR)
  expect(parseSearch("a".repeat(MAX_SEARCH_TEXT)).error).toBeNull()
  expect(parseSearch("a".repeat(MAX_SEARCH_TEXT + 1)).error).toBe(SEARCH_TEXT_ERROR)
  expect(parseSearch(`label:${"a".repeat(MAX_SEARCH_TEXT + 1)}`).error).toBe(SEARCH_TEXT_ERROR)
})

test("menu rewrites replace only their qualifier and quote values losslessly", () => {
  expect(rewriteQualifier('fix label:old -label:keep draft:true', "label", ["needs review", "one,two"])).toBe('fix -label:keep draft:true label:"needs review","one,two"')
  expect(parseSearch(rewriteQualifier("", "label", ['say "hello"'])).filters.labels).toEqual(['say "hello"'])
  expect(rewriteQualifier("fix draft:false checks:pending", "draft", [])).toBe("fix checks:pending")
})
