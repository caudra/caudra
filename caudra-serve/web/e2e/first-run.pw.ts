import { expect, test } from "@playwright/test"

import { choosePlace, sessionAfter } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { chooseTab } from "./tabs"

test("Home guides the first session on a new server", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the two viewports share one server; only its first run is empty")
  const hub = await runtime()
  await signIn(page, hub)
  const home = page.getByTestId("home-page").filter({ visible: true })
  const checklist = home.getByRole("region", { name: "Getting started" })
  await expect(checklist.getByRole("button", { name: "Add a project folder" })).toBeVisible()
  await expect(checklist.getByRole("listitem").filter({ hasText: "Connect a model provider" })).toContainText("scripted")
  const flow = await choosePlace(home, hub.project)
  await expect(checklist.getByRole("listitem").filter({ hasText: "Add a project folder" })).toContainText("Done")
  await checklist.getByRole("button", { name: "Start your first session" }).click()
  await expect(flow.getByTestId("starter-prompt")).toBeFocused()
  await flow.getByTestId("new-session").click()
  await sessionAfter(page, "/")
  await chooseTab(page, scope => scope.getByTestId("home-tab"))
  await expect(home).toBeVisible()
  await expect(checklist).toHaveCount(0)
})
