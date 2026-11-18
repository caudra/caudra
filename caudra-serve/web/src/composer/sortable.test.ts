import { expect, test } from "bun:test"

import type { DropTarget, Section } from "@/composer/lanes"
import { dragPlan, slotAt, travel, type DragPlan, type SectionLayout, type Travel } from "#web/composer/sortable"

const LAYOUT: SectionLayout[] = [
  { section: "guide", top: 0, bottom: 60, rows: [{ id: 1, top: 20, bottom: 60 }] },
  {
    section: "next",
    top: 60,
    bottom: 160,
    rows: [
      { id: 2, top: 80, bottom: 120 },
      { id: 3, top: 120, bottom: 160 },
    ],
  },
]

test.each([
  ["above the first row's middle", 30, { section: "guide", slot: 0 }],
  ["below the first row's middle", 50, { section: "guide", slot: 1 }],
  ["on the next section's heading", 70, { section: "next", slot: 0 }],
  ["between two rows", 110, { section: "next", slot: 1 }],
  ["past the last section", 400, { section: "next", slot: 2 }],
] as const)("a drop %s lands in that section's slot", (_, y, landing) => {
  expect(slotAt(LAYOUT, y)).toEqual(landing)
})

test("a tray with no sections takes no drop", () => {
  expect(slotAt([], 10)).toBeNull()
})

const G1 = 10
const G2 = 11
const N1 = 1
const N2 = 2
const N3 = 3
const COMPACT = 4
const N5 = 5
const GAP = 4
/** Every row 40 tall: one row and the gap below it. */
const PITCH = 44

/** Guide holds two rows; Up next three, a `/compact`, and one more past it. */
const TRAY: SectionLayout[] = [
  {
    section: "guide",
    top: 0,
    bottom: 108,
    rows: [
      { id: G1, top: 20, bottom: 60 },
      { id: G2, top: 64, bottom: 104 },
    ],
  },
  {
    section: "next",
    top: 108,
    bottom: 348,
    rows: [
      { id: N1, top: 128, bottom: 168 },
      { id: N2, top: 172, bottom: 212 },
      { id: N3, top: 216, bottom: 256 },
      { id: COMPACT, top: 260, bottom: 300 },
      { id: N5, top: 304, bottom: 344 },
    ],
  },
]

function place(section: Section, slot: number): DropTarget {
  return { kind: "place", section, slot, before: null, unchanged: false }
}

function lane(section: Section, slot: number): DropTarget {
  return { kind: "lane", section, slot, admission: section === "guide" ? "steer" : "queue" }
}

test.each<[string, number, DropTarget | null, DragPlan]>([
  [
    "up one place",
    N3,
    place("next", 1),
    { sections: [0, 0], rows: [[0, 0], [0, PITCH, 0, 0, 0]], grow: 0, slot: { top: 172, bottom: 212 } },
  ],
  [
    "to a section's first slot, below its heading",
    N3,
    place("next", 0),
    { sections: [0, 0], rows: [[0, 0], [PITCH, PITCH, 0, 0, 0]], grow: 0, slot: { top: 128, bottom: 168 } },
  ],
  [
    "down one place",
    N1,
    place("next", 2),
    { sections: [0, 0], rows: [[0, 0], [0, -PITCH, 0, 0, 0]], grow: 0, slot: { top: 172, bottom: 212 } },
  ],
  [
    "to the last slot before a compact, which stays",
    N1,
    place("next", 3),
    { sections: [0, 0], rows: [[0, 0], [0, -PITCH, -PITCH, 0, 0]], grow: 0, slot: { top: 216, bottom: 256 } },
  ],
  [
    "to a section's last slot",
    G1,
    place("guide", 2),
    { sections: [0, 0], rows: [[0, -PITCH], [0, 0, 0, 0, 0]], grow: 0, slot: { top: 64, bottom: 104 } },
  ],
  [
    "back where it was",
    N2,
    place("next", 1),
    { sections: [0, 0], rows: [[0, 0], [0, 0, 0, 0, 0]], grow: 0, slot: { top: 172, bottom: 212 } },
  ],
  [
    "into a later section's end",
    G2,
    lane("next", 5),
    { sections: [0, -PITCH], rows: [[0, 0], [0, 0, 0, 0, 0]], grow: PITCH, slot: { top: 304, bottom: 344 } },
  ],
  [
    "into a later section's first slot",
    G1,
    lane("next", 0),
    { sections: [0, -PITCH], rows: [[0, -PITCH], [PITCH, PITCH, PITCH, PITCH, PITCH]], grow: PITCH, slot: { top: 84, bottom: 124 } },
  ],
  [
    "into an earlier section's end",
    N1,
    lane("guide", 2),
    { sections: [0, PITCH], rows: [[0, 0], [0, -PITCH, -PITCH, -PITCH, -PITCH]], grow: PITCH, slot: { top: 108, bottom: 148 } },
  ],
  [
    "where no drop is legal",
    N1,
    null,
    { sections: [0, 0], rows: [[0, 0], [0, 0, 0, 0, 0]], grow: 0, slot: null },
  ],
])("a row dragged %s slides the rows between aside", (_, id, target, plan) => {
  expect(dragPlan(TRAY, id, target, GAP)).toEqual(plan)
})

/** Guide drawn empty as a target above one prompt in Up next. */
const EMPTY_GUIDE: SectionLayout[] = [
  { section: "guide", top: 0, bottom: 68, rows: [], area: { top: 24, bottom: 64 } },
  { section: "next", top: 68, bottom: 132, rows: [{ id: N1, top: 88, bottom: 128 }] },
]

test("a row dragged onto an empty lane lands in the room it holds, and nothing slides", () => {
  expect(slotAt(EMPTY_GUIDE, 40)).toEqual({ section: "guide", slot: 0 })
  expect(dragPlan(EMPTY_GUIDE, N1, lane("guide", 0), GAP)).toEqual({ sections: [0, 0], rows: [[], [0]], grow: 0, slot: { top: 24, bottom: 64 } })
})

const FREE: Travel = { highest: -Infinity, lowest: Infinity }
const GONE = 99

test.each<[string, number, number[], Travel]>([
  ["above a compact stops with its foot on the compact's top", N1, [COMPACT], { highest: -Infinity, lowest: 220 }],
  ["below a compact stops with its top on the compact's foot", N5, [COMPACT], { highest: 300, lowest: Infinity }],
  ["between two compacts stops at both", N2, [N1, COMPACT], { highest: 168, lowest: 220 }],
  ["in a section with no compact goes anywhere", G1, [COMPACT], FREE],
  ["that left the tray goes anywhere", GONE, [COMPACT], FREE],
])("a dragged row %s", (_, id, barriers, bounds) => {
  expect(travel(TRAY, id, new Set(barriers))).toEqual(bounds)
})
