import type { DiffStructure } from "./model"

export type Fixture = { old: string; next: string; structure: DiffStructure }

export const MOVES: Fixture = {
  old: "fn first() {\n    one();\n    two();\n    three();\n}\n\nfn middle() {}\n\nfn last() {}\n",
  next: "fn middle() {}\n\nfn last() {}\n\nfn first() {\n    one();\n    two();\n    three();\n}\n",
  structure: {"version": 1, "engine": "syntax:rust", "badge": "moved", "stat": {"added": 4, "removed": 4}, "old_hash": "772857af40b1148429b16f09280e6b7c4f48748509f98570219743eb11542773", "new_hash": "4dd486bcd22a76a096b2f08101bb6892112b1c319cbc580f461f61b679061d33", "moves": [{"id": 0, "before": [7, 10], "after": [1, 4]}], "hunks": [{"before_start": 1, "after_start": 1, "kind": "Moved", "folds": [], "rows": [["+", 1, [[0, 14, "m", 0]]], ["+", 2, []], ["+", 3, [[0, 12, "m", 0]]], ["+", 4, []], ["=", 1, 5], ["=", 2, 6], ["=", 3, 7], ["=", 4, 8], ["=", 5, 9], ["-", 6, []], ["-", 7, [[0, 14, "m", 0]]], ["-", 8, []], ["-", 9, [[0, 12, "m", 0]]]]}]},
}
export const REINDENT: Fixture = {
  old: "start\nkeep\n    indented\nend\n",
  next: "start\nkeep\n        indented\nend\n",
  structure: {"version": 1, "engine": "line:no_grammar", "badge": "whitespace only", "stat": {"added": 1, "removed": 1}, "old_hash": "4de9b6a72b7e22d80b77381f66b090f1352789b0b39044b194d906b364c8c70b", "new_hash": "d46f5f8cd3625be852ed2df0c5f60e2e48ff9f305198398a78b5115f7d3dcdc1", "moves": [], "hunks": [{"before_start": 1, "after_start": 1, "kind": "Whitespace", "folds": [], "rows": [["=", 1, 1], ["=", 2, 2], ["~", 3, 3, [[0, 4, "w"]], [[0, 8, "w"]]], ["=", 4, 4]]}]},
}
export const FOLDS: Fixture = {
  old: "fn main() {\n    let value_0 = compute(0);\n    let value_1 = compute(1);\n    let value_2 = compute(2);\n    let value_3 = compute(3);\n    let value_4 = compute(4);\n    let value_5 = compute(5);\n}\n",
  next: "fn main() {\n    {\n        let value_0 = compute(0);\n        let value_1 = compute(1);\n        let value_2 = compute(2);\n        let value_3 = compute(3);\n        let value_4 = compute(4);\n        let value_5 = compute(5);\n    }\n}\n",
  structure: {"version": 1, "engine": "syntax:rust", "stat": {"added": 8, "removed": 6}, "old_hash": "66a5cb536d36888f119a0b85050281fb9c97b1c694d108ad4bc20eef9a24dc78", "new_hash": "b8c096fa276091bc6a4016de950ec46456331723194a4733cafa242521ff117d", "moves": [], "hunks": [{"before_start": 1, "after_start": 1, "kind": "Edited", "folds": [[2, 8]], "rows": [["=", 1, 1], ["+", 2, [[0, 5, "c"]]], ["~", 2, 3, [[0, 4, "w"]], [[0, 8, "w"]]], ["~", 3, 4, [[0, 4, "w"]], [[0, 8, "w"]]], ["~", 4, 5, [[0, 4, "w"]], [[0, 8, "w"]]], ["~", 5, 6, [[0, 4, "w"]], [[0, 8, "w"]]], ["~", 6, 7, [[0, 4, "w"]], [[0, 8, "w"]]], ["~", 7, 8, [[0, 4, "w"]], [[0, 8, "w"]]], ["+", 9, [[0, 5, "c"]]], ["=", 8, 10]]}]},
}
export const EDIT: Fixture = {
  old: "fn main() {\n    let total = 1;\n}\n",
  next: "fn main() {\n    let total = 2;\n}\n",
  structure: {"version": 1, "engine": "syntax:rust", "stat": {"added": 1, "removed": 1}, "old_hash": "ca6ad96269a75a032ef2c774a183a0be77db67caf7c4fb2c8085fc48afd1e90e", "new_hash": "7dee2b2276cd22891aad83a32d3c03f034bf089db8d44bf56e0d18f7f2520b0c", "moves": [], "hunks": [{"before_start": 1, "after_start": 1, "kind": "Edited", "folds": [], "rows": [["=", 1, 1], ["-", 2, [[16, 17, "c"]]], ["+", 2, [[16, 17, "c"]]], ["=", 3, 3]]}]},
}
