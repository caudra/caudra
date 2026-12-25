package ai.caudra.android

import ai.caudra.android.network.Server
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextReplacement
import androidx.test.platform.app.InstrumentationRegistry
import java.util.UUID
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class HubSwitcherTest {
    @get:Rule val ui = createComposeRule()
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val profiles = HubProfiles(app)
    private val studio = Server(UUID.randomUUID().toString(), "Studio")
    private val laptop = Server(UUID.randomUUID().toString(), "Laptop")
    private var action: String? = null

    @After fun reset() {
        profiles.update(studio.id, HubProfile())
        profiles.update(laptop.id, HubProfile())
    }

    private fun show(others: List<Server> = emptyList(), offline: Boolean = false, spaces: (() -> Unit)? = null, lock: (() -> Unit)? = null) {
        val state = HubState(active = studio, servers = listOf(studio) + others, offline = offline, live = !offline)
        ui.setContent { CaudraTheme {
            HubSwitcher(state, studio, profiles, { "Address of ${it.name}" }, {}, { action = it.id },
                { action = "reconnect" }, spaces, { action = "settings" }, { action = "add" }, lock)
        } }
    }

    @Test fun oneOfflineHubOffersReconnectWithoutExtraSwitchOrLockActions() {
        show(offline = true)
        ui.onNodeWithText("Offline").assertIsDisplayed()
        ui.onNodeWithText("Switch hub").assertDoesNotExist()
        ui.onNodeWithText("Spaces").assertDoesNotExist()
        ui.onNodeWithText("Lock now").assertDoesNotExist()
        ui.onNodeWithText("Reconnect").performClick()
        ui.runOnIdle { assertEquals("reconnect", action) }
        ui.onNodeWithText("Settings").performClick()
        ui.runOnIdle { assertEquals("settings", action) }
    }

    @Test fun switchSpacesAndLockTargetTheRightAction() {
        show(listOf(laptop, Server("fixture-build", "Build server")), spaces = { action = "spaces" }) { action = "lock" }
        ui.onNodeWithText("Connected").assertIsDisplayed()
        ui.onNodeWithText("Address of Laptop").assertDoesNotExist()
        ui.onNodeWithText("Laptop").performClick()
        ui.runOnIdle { assertEquals(laptop.id, action) }
        ui.onNodeWithText("Spaces").performClick()
        ui.runOnIdle { assertEquals("spaces", action) }
        ui.onNodeWithText("Lock now").performClick()
        ui.runOnIdle { assertEquals("lock", action) }
    }

    @Test fun manyHubsKeepActionsVisibleAndDisambiguateNicknames() {
        profiles.update(laptop.id, HubProfile("Studio"))
        show(listOf(laptop) + List(30) { Server("fixture-$it", "Hub $it") })
        ui.onNodeWithText("Settings").assertIsDisplayed()
        ui.onNodeWithText("Connect another hub").assertIsDisplayed()
        ui.onNodeWithText("Address of Laptop").performClick()
        ui.runOnIdle { assertEquals(laptop.id, action) }
    }

    @Test fun nicknameAndColorAreLocalPersistentAndResettable() {
        ui.setContent { CaudraTheme { HubAppearance(studio, profiles) } }
        ui.onNodeWithText("Nickname and color").performClick()
        ui.onNode(hasSetTextAction()).performTextReplacement("  Work  ")
        ui.onNodeWithContentDescription("Teal").performScrollTo().performClick()
        ui.onNodeWithText("Save").performClick()
        ui.runOnIdle {
            val reloaded = HubProfiles(app)
            assertEquals("Work", reloaded.display(studio).name)
            assertEquals(HubColor.Teal, reloaded.color(studio))
            assertEquals("Studio", studio.name)
            assertEquals(laptop, reloaded.display(laptop))
        }
        ui.onNodeWithText("Nickname and color").performClick()
        ui.onNodeWithText("Reset to defaults").performScrollTo().performClick()
        ui.onNodeWithText("Save").performClick()
        ui.runOnIdle { assertEquals(HubProfile(), HubProfiles(app)[studio.id]) }
    }
}
