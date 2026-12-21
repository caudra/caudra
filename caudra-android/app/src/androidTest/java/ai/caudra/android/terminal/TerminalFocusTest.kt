package ai.caudra.android.terminal

import ai.caudra.android.network.Credentials
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerStore
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.compose.material3.Button
import androidx.compose.material3.Text
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.click
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class TerminalFocusTest {
    @get:Rule val ui = createAndroidComposeRule<ComponentActivity>()

    @Test fun hardwareInputAfterTouchNavigationStaysInTheShell() {
        val client = ServerClient(object : ServerStore {
            override fun read() = emptyList<Credentials>()
            override fun write(records: List<Credentials>) = Unit
        })
        val link = TerminalLink(client, Server("local", "Desk"), 1L, "Shell")
        val open = mutableStateOf(false)
        ui.setContent {
            if (open.value) TerminalScreen(link, { open.value = false }, {})
            else Button({ open.value = true }) { Text("Open shell") }
        }
        ui.onNodeWithText("Open shell").performTouchInput { click() }
        ui.waitForIdle()
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.sendKeyDownUpSync(KeyEvent.KEYCODE_A)
        instrumentation.sendKeyDownUpSync(KeyEvent.KEYCODE_B)
        instrumentation.sendKeyDownUpSync(KeyEvent.KEYCODE_ENTER)
        ui.runOnIdle {
            assertTrue(open.value)
            assertTrue(ui.activity.currentFocus is TerminalView)
        }
    }
}
