const spec = JSON.parse(document.getElementById("spec").textContent)
const { rows, pageSize = 10, title } = spec
const main = document.querySelector("main")
function add(parent, tag, text = "", className = "") {
  const node = document.createElement(tag)
  node.textContent = text
  if (className) node.className = className
  parent.append(node)
  return node
}
function cell(row, key) {
  return Object.hasOwn(row, key) ? row[key] : null
}

const header = add(main, "header")
if (title) {
  document.title = title
  if (parent === window) add(header, "h1", title)
}
const grid = add(main, "section")
function buildTable() {
  const keys = spec.columns ?? [...new Set(rows.flatMap(row => Object.keys(row)))]
  const columns = keys.map(column => {
    const { key, label = key, type } = typeof column === "string" ? { key: column } : column
    const numeric = type ? type === "number" : rows.every(row => cell(row, key) == null || typeof cell(row, key) === "number")
    return { key, label, numeric }
  })
  const controls = add(grid, "div", "", "controls")
  const search = add(controls, "input")
  search.type = "search"
  search.placeholder = "Search rows"
  search.setAttribute("aria-label", search.placeholder)
  const count = add(controls, "output")
  const reset = add(controls, "button", "Reset")
  controls.hidden = !spec.search && rows.length <= pageSize

  const scroll = add(grid, "div", "", "scroll")
  scroll.tabIndex = 0
  scroll.setAttribute("role", "region")
  scroll.setAttribute("aria-label", title || "Table")
  const table = add(scroll, "table")
  const head = table.createTHead().insertRow()
  const body = table.createTBody()
  const pager = add(grid, "footer")
  const prev = add(pager, "button", "Previous")
  const pageNumber = add(pager, "output")
  const next = add(pager, "button", "Next")
  let page = 0
  let matches = rows
  let sortBy, descending

  function showPage() {
    const start = page * pageSize
    body.replaceChildren()
    for (const row of matches.slice(start, start + pageSize)) {
      const tr = body.insertRow()
      for (const { key, numeric } of columns) {
        const value = cell(row, key)
        add(tr, "td", value ?? "—", numeric ? "number" : "")
      }
    }
    const pages = Math.ceil(matches.length / pageSize)
    pager.hidden = pages <= 1
    pageNumber.textContent = `Page ${page + 1} of ${pages}`
    prev.disabled = page === 0
    next.disabled = page >= pages - 1
    reset.disabled = !sortBy && !search.value && !page
    scroll.scrollTop = 0
  }

  const text = new Intl.Collator()
  function compare(a, b) {
    const left = cell(a, sortBy.key), right = cell(b, sortBy.key)
    if (left == null || right == null) return Number(left == null) - Number(right == null)
    // Fixed-width ISO dates sort chronologically as text.
    const order = sortBy.numeric ? left - right : text.compare(left, right)
    return descending ? -order : order
  }
  function update() {
    const query = search.value.toLowerCase().trim()
    matches = rows.filter(row => !query || columns.some(({ key }) =>
      String(cell(row, key) ?? "").toLowerCase().includes(query)))
    if (sortBy) matches.sort(compare)
    count.textContent = `${matches.length} of ${rows.length} rows`
    for (const column of columns) {
      if (column === sortBy) column.th.setAttribute("aria-sort", descending ? "descending" : "ascending")
      else column.th.removeAttribute("aria-sort")
    }
    page = 0
    showPage()
  }
  for (const column of columns) {
    const th = add(head, "th", "", column.numeric ? "number" : "")
    th.scope = "col"
    column.th = th
    add(th, "button", column.label).onclick = () => {
      descending = sortBy === column && !descending
      sortBy = column
      update()
    }
  }
  prev.onclick = () => { page--; showPage() }
  next.onclick = () => { page++; showPage() }
  search.oninput = update
  reset.onclick = () => {
    sortBy = undefined
    search.value = ""
    update()
    search.focus()
  }
  update()
}
if (!spec.type) buildTable()
