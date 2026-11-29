import { isFields, pointsOf, strokeWidthOf, type Fields, type Point } from "./restore"

/** The pinned renderer outlines a freehand stroke with perfect-freehand at this many stroke widths
 * across, or, for a stroke of constant width, with the laser pointer at this many (element
 * `index.js:16207-16251`). Restore gives a stroke without a streamline this one. */
const VARIABLE_SIZE = 4.25
const CONSTANT_SIZE = 1.4
const CONSTANT = "constant"
const DEFAULT_STREAMLINE = 0.5
/** getStrokePoints moves each point this share of the way to the next input point: 0.15, and 0.85
 * times one less the streamline. A two-point input becomes five points a quarter apart, the later
 * four without a pressure, and an input point without a pressure takes the first or the later default. */
const STREAMLINE_LEAST = 0.15
const STREAMLINE_SPAN = 0.85
const EXPANDED = 5
const QUARTERS = 4
const FIRST_PRESSURE = 0.25
const PRESSURE = 0.5
/** getStrokeOutlinePoints averages the pressure of this many first points, moves a simulated
 * pressure this share of its speed toward the next, and skips the points this close to the end. */
const PRESSURE_RUN = 10
const SIMULATED_RATE = 0.275
const END_SKIP = 3
/** Its outline points: 14 a side at a corner, a start cap of 13 and an end cap of 29, 13 for a
 * stroke of one kept point, and 2 for a last point that is not a corner. */
const CORNER_POINTS = 28
const CAP_POINTS = 42
const SINGLE_POINTS = 13
const LAST_POINTS = 2
/** Each side keeps a point once it lies over this share of the size from its last, at a radius
 * within these shares of the size, never under the floor, that grows at most this much a unit of
 * pressure: sine easing of a thinning of 0.6, rounded outward. */
const SMOOTHING = 0.5
const RADIUS_LEAST = 0.309
const RADIUS_MOST = 0.952
const RADIUS_FLOOR = 0.01
const PRESSURE_SLOPE = 0.9425
/** What the simulation allows for the engines' rounding, which it does not reproduce bit for bit:
 * a dot product of unit vectors, a share of a running length, and a share and an amount of the
 * distance a side moves. A stroke a skip of which falls within them, or one with a step whose
 * larger part is under the floor, where `Math.hypot` loses precision, counts as all corners. */
const CORNER_TOLERANCE = 1e-12
const SKIP_TOLERANCE = 1e-9
const SIDE_ROUNDING = 1e-9
const SIDE_SLACK = 1e-9
const STEP_FLOOR = 1e-300
/** The laser pointer re-measures its tail for each point while the tail runs at most 50 units, and
 * turns a corner, of 14 outline points, where a point's segments meet under 75 degrees: a dot
 * product of their directions above cos 75.5 degrees counts one. Any other point adds 2. Its caps
 * add 17 at the start (1 when the size is at most 0.1), 48 at the end, and 1 to close, and a stroke
 * of one or two points draws 33 or 35, or nothing under half a unit. */
const TAIL_RUN = 50
const TAIL_SLACK = 1e-9
const CORNER_DOT = 0.25
const LASER_CORNER_POINTS = 14
const LASER_SIDE_POINTS = 2
const LASER_START_CAP = 17
const LASER_DOT_CAP = 1
const LASER_START_LEAST = 0.1
const LASER_END_CAP = 48
const LASER_CLOSE = 1
const LASER_LEAST = 0.5
const LASER_ONE = 33
const LASER_TWO = 35
/** The fields of the input and kept points the simulation holds: x, y, and pressure or NaN; and x, y,
 * pressure, the distance from the point before, the running length, and the unit direction back to
 * the point before. The laser pointer's points hold x, y, and the running length. */
const INPUT_FIELDS = 3
const KEPT_FIELDS = 7
const [X, Y, PRESSURE_FIELD, DISTANCE, RUN, BACK_X, BACK_Y] = [0, 1, 2, 3, 4, 5, 6]
const LASER_FIELDS = 3
const LASER_RUN = 2

/** The most points the pinned renderer's outline of a freehand stroke holds, and, for a stroke of
 * constant width, the most segments its laser pointer measures as it adds the points. */
export interface FreedrawOutline {
  points: number
  measures: number
}

let scratch = new Float64Array(0)

/** What the pinned renderer makes of `element`, a freehand stroke a picture draws, which holds two
 * points or more, as an upper bound that both engines keep to: it simulates the outline with
 * `+ - * /` and square roots alone. */
export function freedrawOutline(element: Fields): FreedrawOutline {
  const options = isFields(element.strokeOptions) ? element.strokeOptions : null
  const streamline = typeof options?.streamline === "number" ? options.streamline : DEFAULT_STREAMLINE
  const points = pointsOf(element)
  const width = strokeWidthOf(element)
  if (options?.variability === CONSTANT) return constantOutline(points, width * CONSTANT_SIZE, streamline)
  const pressures = Array.isArray(element.pressures) && element.simulatePressure !== true ? (element.pressures as unknown[]) : []
  const simulated = element.simulatePressure === true || element.simulatePressure === undefined
  return { points: variableOutline(points, pressures, simulated, width * VARIABLE_SIZE, streamline), measures: 0 }
}

function room(size: number): Float64Array {
  if (scratch.length < size) scratch = new Float64Array(size)
  return scratch
}

/** The most points perfect-freehand's outline of a stroke holds (element `index.js:2511-2612`). */
function variableOutline(points: readonly Point[], pressures: readonly unknown[], simulated: boolean, size: number, streamline: number): number {
  const count = points.length === 2 ? EXPANDED : points.length
  const buffer = room(count * (INPUT_FIELDS + KEPT_FIELDS))
  const kept = buffer.subarray(count * INPUT_FIELDS)
  readInput(points, pressures, buffer)
  const keptCount = strokePoints(buffer, count, size, streamline, kept)
  const allCorners = CORNER_POINTS * count + CAP_POINTS
  if (keptCount === null) return allCorners
  if (keptCount === 1) return SINGLE_POINTS
  return outlinePoints(kept, keptCount, simulated, size) ?? allCorners
}

function pressureOf(pressures: readonly unknown[], index: number): number {
  const pressure = pressures[index]
  return typeof pressure === "number" ? pressure : Number.NaN
}

/** The points getStrokePoints reads, a two-point stroke as five points a quarter apart. */
function readInput(points: readonly Point[], pressures: readonly unknown[], input: Float64Array): void {
  if (points.length === 2) {
    const [[firstX, firstY], [endX, endY]] = points
    for (let step = 0; step < EXPANDED; step++) {
      input[step * INPUT_FIELDS + X] = step === 0 ? firstX : firstX + (endX - firstX) * (step / QUARTERS)
      input[step * INPUT_FIELDS + Y] = step === 0 ? firstY : firstY + (endY - firstY) * (step / QUARTERS)
      input[step * INPUT_FIELDS + PRESSURE_FIELD] = step === 0 ? pressureOf(pressures, 0) : Number.NaN
    }
    return
  }
  for (let index = 0; index < points.length; index++) {
    input[index * INPUT_FIELDS + X] = points[index][0]
    input[index * INPUT_FIELDS + Y] = points[index][1]
    input[index * INPUT_FIELDS + PRESSURE_FIELD] = pressureOf(pressures, index)
  }
}

/** getStrokePoints: each point moved toward the next input point but the last, a point that lands
 * on the one before dropped, and the points before the run first reaches the size skipped, but the
 * last. Writes the kept points to `kept` and answers how many, or null when the simulation cannot
 * tell whether the pin skips a point. */
function strokePoints(input: Float64Array, count: number, size: number, streamline: number, kept: Float64Array): number | null {
  const share = STREAMLINE_LEAST + (1 - streamline) * STREAMLINE_SPAN
  const last = count - 1
  kept[X] = input[X]
  kept[Y] = input[Y]
  kept[PRESSURE_FIELD] = input[PRESSURE_FIELD] >= 0 ? input[PRESSURE_FIELD] : FIRST_PRESSURE
  kept[DISTANCE] = 0
  kept[RUN] = 0
  let keptCount = 1
  let run = 0
  let started = false
  for (let index = 1; index < count; index++) {
    const from = (keptCount - 1) * KEPT_FIELDS
    const inputX = input[index * INPUT_FIELDS + X]
    const inputY = input[index * INPUT_FIELDS + Y]
    const x = index === last ? inputX : kept[from + X] + (inputX - kept[from + X]) * share
    const y = index === last ? inputY : kept[from + Y] + (inputY - kept[from + Y]) * share
    const backX = kept[from + X] - x
    const backY = kept[from + Y] - y
    if (backX === 0 && backY === 0) continue
    const scale = Math.max(Math.abs(backX), Math.abs(backY))
    if (scale < STEP_FLOOR) return null
    const unitX = backX / scale
    const unitY = backY / scale
    const length = Math.sqrt(unitX * unitX + unitY * unitY)
    const distance = scale * length
    run += distance
    if (index < last && !started) {
      if (Math.abs(run - size) <= SKIP_TOLERANCE * size) return null
      if (run < size) continue
      started = true
    }
    const to = keptCount * KEPT_FIELDS
    const pressure = input[index * INPUT_FIELDS + PRESSURE_FIELD]
    kept[to + X] = x
    kept[to + Y] = y
    kept[to + PRESSURE_FIELD] = pressure >= 0 ? pressure : PRESSURE
    kept[to + DISTANCE] = distance
    kept[to + RUN] = run
    kept[to + BACK_X] = unitX / length
    kept[to + BACK_Y] = unitY / length
    keptCount++
  }
  kept[BACK_X] = kept[KEPT_FIELDS + BACK_X]
  kept[BACK_Y] = kept[KEPT_FIELDS + BACK_Y]
  return keptCount
}

/** The most points getStrokeOutlinePoints makes of `count` kept points, at least two, or null when
 * the simulation cannot tell whether the pin skips a point. A point before the last is a corner when
 * its direction and the next one's have a negative dot product: the other corner test, against the
 * direction of the last point that is not one, cannot hold there, as the point before is either a
 * corner whose test of the next direction holds, which suppresses it, or that direction itself. The
 * last point counts as a corner unless its direction and that one's have a dot product of at least
 * the tolerance. Between corners, each side keeps a point at most once each time the distance its
 * point may move, by the step, the turn of the normal at either radius, and the change in radius,
 * adds up past the smoothing distance. The pressure a simulated pressure moves from is tracked as a
 * range, which a corner within the tolerance widens. */
function outlinePoints(kept: Float64Array, count: number, simulated: boolean, size: number): number | null {
  const total = kept[(count - 1) * KEPT_FIELDS + RUN]
  const runEnd = Math.min(PRESSURE_RUN, count)
  let average = kept[PRESSURE_FIELD]
  for (let index = 0; index < runEnd; index++) {
    const own = simulated ? movedPressure(average, kept[index * KEPT_FIELDS + DISTANCE], size) : kept[index * KEPT_FIELDS + PRESSURE_FIELD]
    average = (average + own) / 2
  }
  const least = RADIUS_LEAST * size
  const most = Math.max(RADIUS_FLOOR, RADIUS_MOST * size)
  const threshold = SMOOTHING * size * (1 - SIDE_ROUNDING) - SIDE_SLACK
  let low = average
  let high = average
  let towardX = kept[BACK_X]
  let towardY = kept[BACK_Y]
  let unsure = false
  let inRun = false
  let normalX = 0
  let normalY = 0
  let left = 0
  let right = 0
  let corners = 0
  let sides = 0
  for (let index = 0; index < count; index++) {
    const at = index * KEPT_FIELDS
    const directionX = kept[at + BACK_X]
    const directionY = kept[at + BACK_Y]
    if (index === count - 1) {
      if (unsure || !(directionX * towardX + directionY * towardY >= CORNER_TOLERANCE)) corners++
      else sides += LAST_POINTS
      continue
    }
    const remaining = total - kept[at + RUN]
    if (Math.abs(remaining - END_SKIP) <= SKIP_TOLERANCE * (total + END_SKIP)) return null
    if (remaining < END_SKIP) continue
    const nextX = kept[at + KEPT_FIELDS + BACK_X]
    const nextY = kept[at + KEPT_FIELDS + BACK_Y]
    const along = directionX * nextX + directionY * nextY
    const distance = kept[at + DISTANCE]
    if (!(along >= CORNER_TOLERANCE)) {
      corners++
      inRun = false
      if (along < -CORNER_TOLERANCE) continue
      unsure = true
      if (!simulated) continue
      low = Math.min(low, movedPressure(low, distance, size))
      high = Math.max(high, movedPressure(high, distance, size))
      continue
    }
    const x = nextX + (directionX - nextX) * along
    const y = nextY + (directionY - nextY) * along
    if (inRun && index > 1) {
      const stepX = kept[at + X] - kept[at - KEPT_FIELDS + X]
      const stepY = kept[at + Y] - kept[at - KEPT_FIELDS + Y]
      const turnX = y - normalY
      const turnY = normalX - x
      const change = simulated ? Math.max(Math.abs(movedPressure(low, distance, size) - low), Math.abs(movedPressure(high, distance, size) - high)) : Math.abs(kept[at + PRESSURE_FIELD] - kept[at - KEPT_FIELDS + PRESSURE_FIELD])
      const grown = PRESSURE_SLOPE * size * change
      left += Math.max(lengthOf(stepX - least * turnX, stepY - least * turnY), lengthOf(stepX - most * turnX, stepY - most * turnY)) + grown
      right += Math.max(lengthOf(stepX + least * turnX, stepY + least * turnY), lengthOf(stepX + most * turnX, stepY + most * turnY)) + grown
      if (!(left <= threshold)) {
        sides++
        left = 0
      }
      if (!(right <= threshold)) {
        sides++
        right = 0
      }
    } else {
      sides += 2
      left = 0
      right = 0
    }
    inRun = true
    normalX = x
    normalY = y
    if (simulated) {
      low = movedPressure(low, distance, size)
      high = movedPressure(high, distance, size)
    }
    towardX = directionX
    towardY = directionY
    unsure = false
  }
  return CORNER_POINTS * corners + sides + CAP_POINTS
}

/** The simulated pressure getStrokeOutlinePoints gives a point `distance` from the one before, from
 * `pressure`: it moves toward one less the speed, a share of the size, by a share of the speed. */
function movedPressure(pressure: number, distance: number, size: number): number {
  const speed = Math.min(1, distance / size)
  return Math.min(1, pressure + (Math.min(1, 1 - speed) - pressure) * (speed * SIMULATED_RATE))
}

/** The most points the laser pointer's outline of a stroke of constant width holds, and the most
 * segments it measures (element `index.js:2725-2970`). Each tail it measures holds at most the points
 * within the last 50 units of the path before the point it adds, which two running sums find. */
function constantOutline(points: readonly Point[], size: number, streamline: number): FreedrawOutline {
  const laser = room(points.length * LASER_FIELDS)
  const share = 1 - streamline
  let count = 0
  let lastX = Number.NaN
  let lastY = Number.NaN
  for (const point of points) {
    const inputX = point[0]
    const inputY = point[1]
    if (inputX === lastX && inputY === lastY) continue
    lastX = inputX
    lastY = inputY
    const to = count * LASER_FIELDS
    if (count === 0) {
      laser[X] = inputX
      laser[Y] = inputY
      laser[LASER_RUN] = 0
      count++
      continue
    }
    const fromX = laser[to - LASER_FIELDS + X]
    const fromY = laser[to - LASER_FIELDS + Y]
    laser[to + X] = streamline > 0 ? fromX + (inputX - fromX) * share : inputX
    laser[to + Y] = streamline > 0 ? fromY + (inputY - fromY) * share : inputY
    laser[to + LASER_RUN] = laser[to - LASER_FIELDS + LASER_RUN] + lengthOf(laser[to + X] - fromX, laser[to + Y] - fromY)
    count++
  }
  let measures = 0
  let tailStart = 1
  for (let index = 1; index < count; index++) {
    const before = laser[(index - 1) * LASER_FIELDS + LASER_RUN]
    const reach = before - TAIL_RUN - TAIL_SLACK * (before + TAIL_RUN)
    while (tailStart < index && laser[tailStart * LASER_FIELDS + LASER_RUN] < reach) tailStart++
    const tail = index - tailStart + 1
    if (tail >= 2) measures += tail
  }
  if (count < 3) return { points: size < LASER_LEAST ? 0 : count === 1 ? LASER_ONE : LASER_TWO, measures }
  let corners = 0
  for (let index = 1; index < count - 1; index++) {
    const at = index * LASER_FIELDS
    const x = laser[at + X]
    const y = laser[at + Y]
    if (laserCorner(laser[at - LASER_FIELDS + X] - x, laser[at - LASER_FIELDS + Y] - y, laser[at + LASER_FIELDS + X] - x, laser[at + LASER_FIELDS + Y] - y)) corners++
  }
  const caps = (size > LASER_START_LEAST ? LASER_START_CAP : LASER_DOT_CAP) + LASER_END_CAP + LASER_CLOSE
  return { points: LASER_CORNER_POINTS * corners + LASER_SIDE_POINTS * (count - 2 - corners) + caps, measures }
}

/** Whether the laser pointer may turn a corner where the segments back and ahead of a point meet:
 * unless both have a length and their directions' dot product is at most `CORNER_DOT`. */
function laserCorner(backX: number, backY: number, aheadX: number, aheadY: number): boolean {
  const back = Math.max(Math.abs(backX), Math.abs(backY))
  const ahead = Math.max(Math.abs(aheadX), Math.abs(aheadY))
  if (!(back > 0 && ahead > 0)) return true
  const ux = backX / back
  const uy = backY / back
  const wx = aheadX / ahead
  const wy = aheadY / ahead
  return !(ux * wx + uy * wy <= CORNER_DOT * Math.sqrt(ux * ux + uy * uy) * Math.sqrt(wx * wx + wy * wy))
}

/** The length of a vector, scaled by its larger part first so that no square underflows or overflows. */
function lengthOf(x: number, y: number): number {
  const scale = Math.max(Math.abs(x), Math.abs(y))
  if (scale === 0) return 0
  const a = x / scale
  const b = y / scale
  return scale * Math.sqrt(a * a + b * b)
}
