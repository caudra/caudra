import { expect, test } from "bun:test"

import { interrupted, interruptionOpen, type Interrupted } from "@/acp/meta"
import {
  NEW_TURN_TOLD,
  NOT_RESUMED_TITLE,
  RESUMED_TITLE,
  TURN_CONTINUES,
  interruptedDetail,
  interruptedTitle,
} from "#web/chat/interrupted-banner"

const TASK = "task-1"
const CUT_OFF_TURN = "Caudra stopped while this session was working, cutting off its turn."
const CUT_OFF_BOTH = "Caudra stopped while this session was working, cutting off its turn and 2 tasks."
const CUT_OFF_TASK = "Caudra stopped while this session was working, cutting off 1 task."
const TASKS_RESTARTED = "The tasks restarted from their last save."
const TASK_NOT_RESTARTED = "The task did not restart."

test.each([
  ["a resumed turn", { main: true, tasks: [], resumed: true }, RESUMED_TITLE, `${CUT_OFF_TURN} ${TURN_CONTINUES}`],
  ["a turn left stopped", { main: true, tasks: [], resumed: false }, NOT_RESUMED_TITLE, `${CUT_OFF_TURN} ${NEW_TURN_TOLD}`],
  [
    "a turn and restarted tasks",
    { main: true, tasks: [TASK, "task-2"], resumed: true },
    RESUMED_TITLE,
    `${CUT_OFF_BOTH} ${TASKS_RESTARTED} ${TURN_CONTINUES}`,
  ],
  [
    "a task left stopped",
    { main: false, tasks: [TASK], resumed: false },
    NOT_RESUMED_TITLE,
    `${CUT_OFF_TASK} ${TASK_NOT_RESTARTED} ${NEW_TURN_TOLD}`,
  ],
])("a notice of %s says what was cut off and what the next prompt does", (_, notice: Interrupted, title, said) => {
  expect([interruptedTitle(notice), interruptedDetail(notice)]).toEqual([title, said])
})

const cutOff = (interrupted: unknown) => ({ caudra: { interrupted } })

test.each([
  ["no meta", undefined, null],
  ["nothing cut off", cutOff({ main: false, tasks: [], resumed: true }), null],
  ["a string for resumed", cutOff({ main: true, tasks: [], resumed: "yes" }), null],
  ["no resumed", cutOff({ main: true, tasks: [] }), null],
  ["a string for main", cutOff({ main: "yes", tasks: [], resumed: true }), null],
  ["null tasks", cutOff({ main: true, tasks: null, resumed: true }), null],
  ["a task that is not a string", cutOff({ main: false, tasks: [TASK, 7], resumed: true }), null],
  ["a cut-off task", cutOff({ main: false, tasks: [TASK], resumed: true }), { main: false, tasks: [TASK], resumed: true }],
])("a load with %s reads as its notice", (_, meta, notice) => {
  expect(interrupted(meta)).toEqual(notice)
})

test.each([
  ["no meta", undefined, false],
  ["a string for the marker", { caudra: { interruptionOpen: "true" } }, false],
  ["a false marker", { caudra: { interruptionOpen: false } }, false],
  ["a notice but no marker", cutOff({ main: true, tasks: [], resumed: true }), false],
  ["the marker", { caudra: { interruptionOpen: true } }, true],
])("a load with %s reads as open only when the host says so", (_, meta, open) => {
  expect(interruptionOpen(meta)).toBe(open)
})
