import { afterEach, beforeEach, expect, spyOn, test, type Mock } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { Sidebar, SidebarProvider, useSidebar } from "#web/components/ui/sidebar"
import { drag, settled, type At } from "#web/test/touch"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const WIDTH = 288
const Y = 400
const ROW = "Session row"
const mounted: Root[] = []
let media: Mock<typeof matchMedia>

beforeEach(() => {
  media = spyOn(window, "matchMedia").mockImplementation(query => ({ matches: true, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  media.mockRestore()
})

function Open() {
  const { setOpenMobile } = useSidebar()
  return <button onClick={() => setOpenMobile(true)}>Open</button>
}

async function mountOpen() {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<SidebarProvider><Open /><Sidebar><button>{ROW}</button></Sidebar></SidebarProvider>))
  await act(async () => button("Open").click())
  Object.defineProperty(sheet()!, "clientWidth", { value: WIDTH })
}

const sheet = () => document.querySelector<HTMLElement>('[data-slot="sidebar"][data-mobile="true"]')
const button = (name: string) => [...document.querySelectorAll("button")].find(element => element.textContent === name)!
const across = (xs: number[]): At[] => xs.map(x => [x, Y])

test("dragging the open sidebar left past the threshold slides it out and closes it", async () => {
  await mountOpen()
  await drag(across([250, 239, 180, 120, 100]), { target: button(ROW) })
  expect(sheet()!.style.transform).toBe(`translateX(${-WIDTH}px)`)

  await settled(sheet()!)
  expect(sheet()).toBeNull()
})

test("a short drag leaves the sidebar open", async () => {
  await mountOpen()
  await drag(across([250, 239, 235, 231, 227]), { target: button(ROW) })
  await settled(sheet()!)

  expect(sheet()).not.toBeNull()
  expect(sheet()!.style.transform).toBe("")
})

test("the sidebar's wrapper styles depend on none of its descendants", async () => {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<SidebarProvider><Sidebar><button>{ROW}</button></Sidebar></SidebarProvider>))

  const wrapper = document.querySelector<HTMLElement>('[data-slot="sidebar-wrapper"]')!
  expect([...wrapper.classList].filter(name => name.includes("has-"))).toEqual([])
})
