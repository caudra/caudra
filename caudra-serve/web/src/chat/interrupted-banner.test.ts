import { expect, test } from "bun:test"

import { interrupted, type Interrupted } from "@/acp/meta"
import { TURN_CONTINUES, interruptedDetail } from "@/chat/interrupted-banner"

const TASK = "task-1"
const CUT_OFF_TURN = "Caudra stopped while this session was working, cutting off its turn."
const CUT_OFF_BOTH = "Caudra stopped while this session was working, cutting off its turn and 2 tasks."
const CUT_OFF_TASK = "Caudra stopped while this session was working, cutting off 1 task."
const TASKS_RESTARTED = "The tasks restarted from their last save."
const TASK_NOT_RESTARTED = "The task did not restart."

test.each([
  ["a turn", { main: true, tasks: [], resumed: false }, `${CUT_OFF_TURN} ${TURN_CONTINUES}`],
  [
    "a turn and restarted tasks",
    { main: true, tasks: [TASK, "task-2"], resumed: true },
    `${CUT_OFF_BOTH} ${TASKS_RESTARTED} ${TURN_CONTINUES}`,
  ],
  ["a task left stopped", { main: false, tasks: [TASK], resumed: false }, `${CUT_OFF_TASK} ${TASK_NOT_RESTARTED}`],
])("a notice of %s says what was cut off and what happens next", (_, notice: Interrupted, said) => {
  expect(interruptedDetail(notice)).toBe(said)
})

test.each([
  ["no meta", undefined, null],
  ["nothing cut off", { caudra: { interrupted: { main: false, tasks: [], resumed: true } } }, null],
  ["a malformed notice", { caudra: { interrupted: { main: "yes", tasks: [7] } } }, null],
  [
    "a cut-off task",
    { caudra: { interrupted: { main: false, tasks: [TASK], resumed: true } } },
    { main: false, tasks: [TASK], resumed: true },
  ],
])("a load with %s reads as its notice", (_, meta, notice) => {
  expect(interrupted(meta)).toEqual(notice)
})
