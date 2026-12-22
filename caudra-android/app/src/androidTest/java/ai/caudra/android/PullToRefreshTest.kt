package ai.caudra.android

import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Place
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasProgressBarRangeInfo
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.unit.dp
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private val PULL_DISTANCE = 400.dp
private const val HOME_TITLE = "Pick up where you left off"

internal fun SemanticsNodeInteraction.pullDown() = performTouchInput { swipeDown(centerY, centerY + PULL_DISTANCE.toPx()) }

class PullToRefreshTest {
    @get:Rule val ui = createComposeRule()
    private val spinner get() = ui.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo.Indeterminate))

    @Test fun pullingHomeRefreshesOnceUntilTheUpdateArrives() {
        val refreshing = mutableStateOf(false)
        var pulls = 0
        val row = Session("1", "self", "Release", "App", "", "idle", 1)
        ui.setContent { CaudraTheme {
            Home(listOf(row), null, {}, {}, refreshing = refreshing.value, refresh = { pulls++; refreshing.value = true })
        } }
        ui.onNodeWithText(HOME_TITLE).pullDown()
        spinner.assertExists()
        ui.onNodeWithText("Release").assertIsDisplayed()
        ui.onNodeWithText(HOME_TITLE).pullDown()
        ui.runOnIdle {
            assertEquals(1, pulls)
            refreshing.value = false
        }
        spinner.assertDoesNotExist()
        ui.onNodeWithText(HOME_TITLE).pullDown()
        ui.runOnIdle { assertEquals(2, pulls) }
    }

    @Test fun updatedRowsKeepTheScrollPosition() {
        val rows = List(40) { Session("$it", "self", "Session $it", "App", "", "idle", 100L - it) }
        val sessions = mutableStateOf(rows)
        val refreshing = mutableStateOf(false)
        ui.setContent { CaudraTheme { Workspace(sessions.value, Filter.All, {}, {}, refreshing = refreshing.value) } }
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("Session 30"))
        ui.runOnIdle { refreshing.value = true }
        ui.onNodeWithText("Session 30").assertIsDisplayed()
        ui.runOnIdle {
            sessions.value = rows.map { it.copy(preview = "Updated") }
            refreshing.value = false
        }
        ui.onNodeWithText("Session 30").assertIsDisplayed()
    }

    @Test fun projectsStayVisibleWhileRefreshingAndAfterAFailure() {
        val generation = mutableIntStateOf(0)
        val update = CompletableDeferred<Catalog>()
        ui.setContent { CaudraTheme {
            Workspace(emptyList(), Filter.All, {}, {}, refresh = generation.intValue, initialProjects = true, pull = { generation.intValue++ }) {
                if (generation.intValue == 0) Catalog(listOf(Place("App", "/repo", "project"))) else update.await()
            }
        } }
        ui.onNodeWithText("/repo").assertIsDisplayed()
        spinner.assertDoesNotExist()
        ui.onNodeWithText("/repo").pullDown()
        spinner.assertExists()
        ui.onNodeWithText("/repo").assertIsDisplayed()
        ui.runOnIdle { update.completeExceptionally(IOException()) }
        spinner.assertDoesNotExist()
        ui.onNodeWithText("/repo").assertIsDisplayed()
        ui.onNodeWithText("Some projects couldn’t load. Refresh to try again.").assertIsDisplayed()
    }
}
