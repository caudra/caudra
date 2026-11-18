import { describe, expect, test } from "bun:test"

import { parseMarkdown, type Block } from "./model"

const LINK = "https://caudra.ai/docs"

describe("parseMarkdown", () => {
  test.each<[string, string, Block[]]>([
    [
      "styled_text_nests",
      "a **b _c_** `d` ~~e~~",
      [
        {
          type: "paragraph",
          children: [
            { type: "text", text: "a " },
            { type: "styled", style: "strong", children: [{ type: "text", text: "b " }, { type: "styled", style: "emphasis", children: [{ type: "text", text: "c" }] }] },
            { type: "text", text: " " },
            { type: "code", text: "d" },
            { type: "text", text: " " },
            { type: "styled", style: "delete", children: [{ type: "text", text: "e" }] },
          ],
        },
      ],
    ],
    ["heading_keeps_its_depth", "## Title", [{ type: "heading", depth: 2, children: [{ type: "text", text: "Title" }] }]],
    ["fenced_code_keeps_language", "```rust\nfn main() {}\n```", [{ type: "code", language: "rust", text: "fn main() {}" }]],
    ["bare_fence_has_no_language", "```\nplain\n```", [{ type: "code", language: null, text: "plain" }]],
    ["rule", "---", [{ type: "rule" }]],
    [
      "web_link_keeps_its_target",
      `[docs](${LINK})`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "docs" }] }] }],
    ],
    [
      "script_link_loses_its_target",
      "[x](javascript:alert(1))",
      [{ type: "paragraph", children: [{ type: "link", href: null, children: [{ type: "text", text: "x" }] }] }],
    ],
    [
      "image_becomes_a_link",
      `![chart](${LINK})`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "chart" }] }] }],
    ],
    [
      "full_reference_link_takes_its_definition",
      `[docs][site]\n\n[site]: ${LINK}`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "docs" }] }] }],
    ],
    [
      "collapsed_reference_link_takes_its_definition",
      `[Site][]\n\n[site]: ${LINK}`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "Site" }] }] }],
    ],
    [
      "shortcut_reference_link_takes_its_definition",
      `[site]\n\n[site]: ${LINK}`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "site" }] }] }],
    ],
    [
      "reference_image_becomes_a_link",
      `![chart][plot]\n\n[plot]: ${LINK}`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "chart" }] }] }],
    ],
    [
      "first_definition_wins",
      `[site]\n\n[site]: ${LINK}\n[site]: https://other.example`,
      [{ type: "paragraph", children: [{ type: "link", href: LINK, children: [{ type: "text", text: "site" }] }] }],
    ],
    [
      "script_reference_loses_its_target",
      "[x]\n\n[x]: javascript:alert(1)",
      [{ type: "paragraph", children: [{ type: "link", href: null, children: [{ type: "text", text: "x" }] }] }],
    ],
    ["raw_html_shows_as_text", "<div>hi</div>", [{ type: "paragraph", children: [{ type: "text", text: "<div>hi</div>" }] }]],
    [
      "quote_holds_blocks",
      "> said",
      [{ type: "quote", children: [{ type: "paragraph", children: [{ type: "text", text: "said" }] }] }],
    ],
  ])("%s", (_name, text, expected) => {
    expect(parseMarkdown(text)).toEqual(expected)
  })

  test("ordered_list_keeps_start_and_tasks", () => {
    expect(parseMarkdown("3. [x] done\n4. [ ] open")).toEqual([
      {
        type: "list",
        ordered: true,
        start: 3,
        items: [
          { checked: true, children: [{ type: "paragraph", children: [{ type: "text", text: "done" }] }] },
          { checked: false, children: [{ type: "paragraph", children: [{ type: "text", text: "open" }] }] },
        ],
      },
    ])
  })

  test("table_splits_header_and_rows", () => {
    expect(parseMarkdown("| a | b |\n| - | - |\n| 1 | `2` |")).toEqual([
      {
        type: "table",
        header: [[{ type: "text", text: "a" }], [{ type: "text", text: "b" }]],
        rows: [[[{ type: "text", text: "1" }], [{ type: "code", text: "2" }]]],
      },
    ])
  })
})
