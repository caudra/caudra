package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val TITLE = "Plan complete"
private const val IMPLEMENT = "Implement plan"
private const val CLEAR = "Clear context and implement"

class PlanReadyTest {
    @get:Rule val ui = createComposeRule()

    @Test fun everyChoiceCanBeMadeAndFoldedAway() {
        val made = mutableListOf<String>()
        val enabled = mutableStateOf(true)
        ui.setContent { CaudraTheme {
            PlanReady(enabled.value, implement = { made += if (it) CLEAR else IMPLEMENT }, refine = { made += REFINE_PLAN }, ask = { made += "ask" })
        } }
        listOf(IMPLEMENT, CLEAR, REFINE_PLAN, "Ask about the plan").forEach { ui.onNodeWithText(it).performClick() }
        ui.runOnIdle { assertEquals(listOf(IMPLEMENT, CLEAR, REFINE_PLAN, "ask"), made) }
        enabled.value = false
        ui.onNodeWithText(IMPLEMENT).assertIsNotEnabled()
        ui.onNodeWithText(TITLE).performClick()
        ui.onNodeWithText(IMPLEMENT).assertDoesNotExist()
        ui.onNodeWithText(TITLE).performClick()
        ui.onNodeWithText(IMPLEMENT).assertIsDisplayed()
    }
}
