import { expect, test } from "@playwright/test"

import { SIGN_IN } from "../client/src/sign-in/text"
import { runtime, signIn } from "./linked-machine"

test("a signed-out browser can replace an expired link with a fresh one", async ({ page }) => {
  await page.goto("/")
  const heading = page.getByRole("heading", { name: SIGN_IN.heading })
  await expect(heading).toBeVisible()
  await page.goto("/#code=garbage")
  await expect(page.getByTestId("sign-in").getByRole("status")).toContainText(/used already or has expired/i)
  await signIn(page, await runtime())
  await expect(heading).not.toBeVisible()
  await expect(page).not.toHaveURL(/#code=/)
})
