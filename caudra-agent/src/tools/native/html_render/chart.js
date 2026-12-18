const { type, x, xLabel = x, xUnit, unit } = spec
const series = [spec.y].flat()
const bar = type === "bar", scatter = type === "scatter"
const shapes = ["●", "◆", "■", "▲", "✚", "▼"]
const withUnit = (value, unit) => unit ? `${value} ${unit}` : String(value)
const chart = add(main, "section")
const toggle = add(header, "button", "View as table")
grid.hidden = true
toggle.onclick = () => {
  if (!grid.hasChildNodes()) buildTable()
  grid.hidden = !grid.hidden
  chart.hidden = !grid.hidden
  toggle.textContent = grid.hidden ? "View as table" : "View as chart"
}
const legend = add(chart, "div", "", "legend")
const readings = series.map((key, index) => {
  const item = add(legend, "span")
  add(item, "b", bar ? "■" : shapes[index], `s${index}`).ariaHidden = "true"
  add(item, "span", key)
  return add(item, "strong")
})
const axis = spec.yLabel ?? (series.length === 1 ? series[0] : "")
if (axis || unit) add(chart, "div", withUnit(axis, unit && axis ? `(${unit})` : unit), "axis")
const scroll = add(chart, "div", "", "scroll")
const plot = add(scroll, "div", "", "plot")
scroll.tabIndex = 0
scroll.setAttribute("role", "slider")
scroll.setAttribute("aria-label", `${title || type + " chart"}. Use arrow keys to inspect rows.`)
scroll.setAttribute("aria-valuemin", 1)
scroll.setAttribute("aria-valuemax", rows.length)
const current = add(chart, "div", "", "current")

function svg(parent, name, attrs) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", name)
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value)
  parent.append(node)
  return node
}

// Keep the full domain even when max - min overflows. A constant has just one tick.
function scale(values) {
  const min = Math.min(...values), max = Math.max(...values)
  const divisor = Number.isFinite(max - min) ? 1 : 2
  const span = max / divisor - min / divisor
  return {
    position: value => span ? (value / divisor - min / divisor) / span : 0.5,
    ticks(steps) {
      const ticks = new Set([min])
      for (let i = 1; i < steps; i++) {
        const tick = (min / divisor + span * (i / steps)) * divisor
        if (tick > min && tick < max) ticks.add(tick)
      }
      ticks.add(max)
      return [...ticks]
    }
  }
}
function labels(ticks) {
  for (let digits = 4; digits <= 16; digits++) {
    const names = ticks.map(value => String(Number(value.toPrecision(digits))))
    if (new Set(names).size === ticks.length) return names
  }
  return ticks.map(String)
}
const values = rows.flatMap(row => series.map(key => cell(row, key))).filter(v => v != null)
if (bar) values.push(0)
const yScale = scale(values)
const xScale = scale(rows.map((row, i) => scatter ? row[x] : i))
const ticks = yScale.ticks(4)
const names = labels(ticks)
const topY = 12, height = 204, bottom = topY + height
const yAt = value => bottom - height * yScale.position(value)
let selected = 0
let points, marker

function select(index) {
  selected = index
  const row = rows[index]
  current.textContent = `${xLabel}: ${withUnit(row[x], xUnit)}`
  const details = series.map((key, i) => {
    const value = cell(row, key)
    readings[i].textContent = value == null ? "No data" : withUnit(value, unit)
    return `${key}: ${readings[i].textContent}`
  })
  scroll.setAttribute("aria-valuenow", index + 1)
  scroll.setAttribute("aria-valuetext", [current.textContent, ...details].join(", "))
  const point = points[index]
  marker.setAttribute("transform", `translate(${point.x})`)
  marker.replaceChildren()
  svg(marker, "line", { y1: topY, y2: bottom, stroke: "currentColor", "stroke-dasharray": "3 4" })
  for (const y of point.ys) {
    if (y != null && !bar) svg(marker, "circle", { cy: y, r: 7, fill: "none", stroke: "currentColor" })
  }
}

function draw(width) {
  plot.replaceChildren()
  const left = Math.max(...names.map(name => add(plot, "span", name, "tick").offsetWidth)) + 14
  plot.replaceChildren()
  const inner = Math.max(130, width - left - 12, bar ? rows.length * series.length * 7 : 0)
  const step = inner / rows.length
  const barWidth = Math.min(42, step * 0.8 / series.length)
  const total = left + inner + 12
  plot.style.width = `${total}px`
  const scene = svg(plot, "svg", { width: total, height: bottom + 32, "aria-hidden": true })
  ticks.forEach((value, i) => {
    const y = yAt(value)
    svg(scene, "line", { x1: left, x2: left + inner, y1: y, y2: y, stroke: "var(--border)" })
    svg(scene, "text", { x: left - 10, y: y + 4, "text-anchor": "end" }).textContent = names[i]
  })
  if (bar) svg(scene, "line", { x1: left, x2: left + inner, y1: yAt(0), y2: yAt(0), stroke: "var(--muted-foreground)" })
  const position = value => left + inner * xScale.position(value)
  const xAt = i => bar ? left + step * (i + 0.5) : position(scatter ? rows[i][x] : i)
  const steps = Math.max(1, Math.min(scatter ? 10 : rows.length - 1, Math.floor(inner / 88)))
  const xTicks = xScale.ticks(steps)
  const xNames = scatter ? labels(xTicks) : null
  const size = Math.min(96, (inner + 36) / xTicks.length - 6)
  let lastEdge = left - 24
  xTicks.forEach((tick, i) => {
    const index = Math.round(tick)
    const px = scatter ? position(tick) : xAt(index)
    const remaining = xTicks.length - i - 1
    const start = Math.min(total - size - remaining * (size + 4), Math.max(lastEdge, px - size / 2))
    const label = add(plot, "span", xNames ? xNames[i] : rows[index][x], "tick")
    label.style.left = `${start}px`
    label.style.width = `${size}px`
    lastEdge = start + size + 4
  })
  points = rows.map((row, i) => ({
    x: xAt(i),
    ys: series.map(key => cell(row, key) == null ? null : yAt(row[key]))
  }))
  series.forEach((_, j) => {
    const group = svg(scene, "g", { class: `s${j}` })
    let path = ""
    points.forEach(({ x, ys }, i) => {
      const y = ys[j]
      if (y == null) return
      if (bar) {
        svg(group, "rect", { x: x + barWidth * (j - series.length / 2), y: Math.min(y, yAt(0)),
          width: barWidth - 1, height: Math.abs(y - yAt(0)), fill: "currentColor" })
      } else {
        if (!scatter) path += `${points[i - 1]?.ys[j] == null ? "M" : "L"}${x},${y}`
        if (scatter || step >= 12 || points[i - 1]?.ys[j] == null || points[i + 1]?.ys[j] == null) {
          svg(group, "text", { x, y, "text-anchor": "middle", dy: ".34em" }).textContent = shapes[j]
        }
      }
    })
    if (path) svg(group, "path", { d: path, fill: "none", stroke: "currentColor", "stroke-width": 2 })
  })
  marker = svg(scene, "g", {})
  select(selected)
}
new ResizeObserver(([entry]) => {
  if (entry.contentRect.width) draw(entry.contentRect.width)
}).observe(scroll)
draw(scroll.clientWidth)

function inspect(event) {
  const rect = plot.getBoundingClientRect()
  const dx = event.clientX - rect.left, dy = event.clientY - rect.top
  let best = Infinity, index = selected
  points.forEach(({ x, ys }, i) => {
    const distance = (x - dx) ** 2 + (scatter ? Math.min(...ys.map(y => y == null ? Infinity : (y - dy) ** 2)) : 0)
    if (distance < best) { best = distance; index = i }
  })
  if (selected !== index) select(index)
}
plot.onpointermove = plot.onpointerdown = inspect
scroll.onkeydown = event => {
  const keys = { ArrowRight: selected + 1, ArrowUp: selected + 1, ArrowLeft: selected - 1,
    ArrowDown: selected - 1, Home: 0, End: rows.length - 1 }
  if (!Object.hasOwn(keys, event.key)) return
  event.preventDefault()
  select(Math.max(0, Math.min(rows.length - 1, keys[event.key])))
  const x = points[selected].x
  if (x < scroll.scrollLeft || x > scroll.scrollLeft + scroll.clientWidth) scroll.scrollLeft = x - scroll.clientWidth / 2
}
