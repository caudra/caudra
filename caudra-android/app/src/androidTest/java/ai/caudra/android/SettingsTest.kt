package ai.caudra.android

import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.notifications.PushStatus
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.test.espresso.Espresso.pressBack
import androidx.test.platform.app.InstrumentationRegistry
import java.util.UUID
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class SettingsTest {
    @get:Rule val ui = createComposeRule()
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val phone = mutableStateOf(PhoneOptions())
    private val previews = mutableStateOf(true)
    private var forgotten = false
    private var closed = false
    private var refreshed = false

    private fun show(offline: Boolean = false) {
        ui.setContent {
            CompositionLocalProvider(LocalPhone provides phone.value) {
                CaudraTheme(dark = phone.value.theme == ThemeChoice.Dark) {
                    SettingsScreen("Desk", offline, null, PushStatus(), previews.value, { phone.value = it },
                        { previews.value = it }, { refreshed = true }, { forgotten = true }, false, { closed = true }) {
                        Text("Delivery options")
                    }
                }
            }
        }
    }

    private fun open(label: String) = ui.onNode(hasText(label) and hasClickAction()).performScrollTo().performClick()
    private fun list() {
        if (ui.onAllNodesWithText("Settings").fetchSemanticsNodes().isEmpty()) pressBack()
        ui.onNodeWithText("Settings").assertIsDisplayed()
    }

    @Test fun phoneChangesApplyAcrossDetailsAndBackReturnsToTheCaller() {
        show()
        open("Appearance")
        ui.onNode(hasText("Dark") and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton))
            .performClick().assertIsSelected()
        list()
        open("Chat")
        ui.onNodeWithText("Animate new replies").assertIsOn().performClick().assertIsOff()
        list()
        open("Terminal")
        ui.onNodeWithContentDescription("Larger text").performScrollTo().performClick()
        ui.runOnIdle { assertEquals(PhoneOptions(ThemeChoice.Dark, false, 14), phone.value) }
        ui.onNodeWithText("Reset to 13 sp").performScrollTo().performClick()
        list()
        open("Notifications")
        ui.onNodeWithText("Delivery options").assertIsDisplayed()
        list()
        pressBack()
        ui.runOnIdle { assertTrue(closed) }
    }

    @Test fun removingLocalDataRequiresConfirmationAndReconnectIsOnlyForOffline() {
        show()
        open("Privacy & storage")
        ui.onNodeWithText("Keep offline previews").performClick()
        ui.onNodeWithText("Cancel").performClick()
        ui.onNodeWithText("Keep offline previews").assertIsOn().performClick()
        ui.onNodeWithText("Remove").performClick()
        ui.onNodeWithText("Keep offline previews").assertIsOff()
        list()
        open("Connection")
        ui.onNodeWithText("Reconnect").assertDoesNotExist()
        ui.onNodeWithText("Forget this computer").performScrollTo().performClick()
        ui.onNodeWithText("Cancel").performClick()
        ui.runOnIdle { assertFalse(forgotten) }
        ui.onNodeWithText("Forget this computer").performClick()
        ui.onNodeWithText("Forget").performClick()
        ui.runOnIdle { assertTrue(forgotten) }
    }

    @Test fun connectionOffersRecoveryWhenOffline() {
        show(offline = true)
        open("Connection")
        ui.onNodeWithText("Reconnect").performScrollTo().performClick()
        ui.runOnIdle { assertTrue(refreshed) }
    }

    @Test fun settingsPersistWithoutMixingComputersOrRevivingDeletedPreviews() {
        val cache = SessionCache(app)
        val one = Server(UUID.randomUUID().toString(), "Office")
        val two = Server(UUID.randomUUID().toString(), "Office")
        val copy = SavedSessions(1, listOf(Session("one", "self", "Project", "", "Notes", "idle", 1)))
        val prefs = PhonePreferences(app)
        val initial = prefs.value
        try {
            val next = PhoneOptions(ThemeChoice.Light, false, 18)
            prefs.update(next)
            assertEquals(next, PhonePreferences(app).value)
            cache.write(one, copy)
            cache.write(two, copy)
            cache.setEnabled(one, false)
            cache.clearDisabled(one)
            val reopened = SessionCache(app)
            assertFalse(reopened.enabled(one))
            reopened.write(one, copy)
            assertEquals("Notes", reopened.read(two)?.rows?.single()?.preview)
            reopened.setEnabled(one, true)
            assertNull(reopened.read(one))
        } finally {
            prefs.update(initial)
            cache.remove(one)
            cache.remove(two)
        }
    }
}
