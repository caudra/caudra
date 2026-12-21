package ai.caudra.android.notifications

import ai.caudra.push.GOOGLE_CHANNEL_NAME
import ai.caudra.push.LiveCards
import ai.caudra.push.LiveStore
import ai.caudra.push.PushNotifications
import ai.caudra.push.PushStore
import ai.caudra.push.liveTag
import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.os.Build
import android.text.Spanned
import android.text.style.StyleSpan
import android.text.style.TypefaceSpan
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.platform.app.InstrumentationRegistry
import java.util.UUID
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class NotificationOfferTest {
    @get:Rule val ui = createComposeRule()

    @Test fun firstSetupOffersGoogleAndNtfyWithoutChoosingForTheUser() {
        val google = PushChannel("own", GOOGLE_CHANNEL_NAME, true, false)
        val ntfy = PushChannel("io.heckel.ntfy", "ntfy", false, false)
        val choices = mutableListOf<PushChannel?>()
        ui.setContent { NotificationOffer("Desk", listOf(ntfy, google), { error("Unexpected decline") }) { choices.add(it) } }
        ui.onNodeWithText("Turn on alerts").assertDoesNotExist()
        ui.onNodeWithText("Use $GOOGLE_CHANNEL_NAME").performClick()
        ui.onNodeWithText("Use ntfy").performClick()
        ui.runOnIdle { assertEquals(listOf(google, ntfy), choices) }
    }
}

class NotificationTest {
    @Test fun anExplicitDeclineSurvivesReopeningWithoutDecidingForAnotherComputer() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val id = UUID.randomUUID().toString()
        val store = PushStore(app)
        assertTrue(!store.hasChoice(id))
        store.allow(id, false)
        val reopened = PushStore(app)
        assertTrue(reopened.hasChoice(id))
        assertTrue(!reopened.allowed(id))
        assertTrue(!reopened.hasChoice("other-$id"))
    }

    @Test fun alertAndLiveProgressHavePrivateTextAndSeparateActions() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(app.packageName, Manifest.permission.POST_NOTIFICATIONS)
        val manager = app.getSystemService(NotificationManager::class.java)
        val instance = "test-alerts"
        val session = "ses_test"
        val tag = liveTag(instance, "self", session)
        val now = System.currentTimeMillis()
        val payload = JSONObject().put("url", "caudra://n/self/s/$session").put("id", session)
            .put("name", "Private project").put("title", "Working").put("body", "Turn finished")
            .put("finished", JSONObject().put("reply", "**Passed**: [checks](https://example.org) on `main`"))
        try {
            assertTrue(PushNotifications.notify(app, payload, instance, "$instance:alert"))
            LiveCards.arm(app, instance, "self", session, now)
            LiveCards.receive(app, payload.put("kind", "live").put("v", 1).put("node", "self").put("session", session)
                .put("gen", now).put("rev", now + 1).put("state", "working").put("expires", now / 1000 + 300), instance)
            val deadline = android.os.SystemClock.elapsedRealtime() + 5000
            while (manager.activeNotifications.none { it.tag == tag } && android.os.SystemClock.elapsedRealtime() < deadline) {
                instrumentation.waitForIdleSync()
            }
            val posted = manager.activeNotifications.associate { it.tag to it.notification }
            val alert = requireNotNull(posted["$instance:alert"])
            assertEquals("Private project", alert.extras.getString(Notification.EXTRA_TITLE))
            assertEquals("Working", alert.publicVersion.extras.getString(Notification.EXTRA_TITLE))
            val expanded = alert.extras.getCharSequence(Notification.EXTRA_BIG_TEXT) as Spanned
            assertEquals("Turn finished\nPassed: checks on main", expanded.toString())
            assertTrue(expanded.getSpans(0, expanded.length, StyleSpan::class.java).isNotEmpty())
            assertTrue(expanded.getSpans(0, expanded.length, TypefaceSpan::class.java).isNotEmpty())
            assertTrue(!alert.publicVersion.extras.containsKey(Notification.EXTRA_BIG_TEXT))
            assertNotNull(alert.contentIntent)
            val card = requireNotNull(posted[tag])
            assertTrue(card.flags and Notification.FLAG_ONGOING_EVENT != 0)
            assertEquals(Notification.VISIBILITY_PRIVATE, card.visibility)
            assertNotNull(card.deleteIntent)
            assertEquals(listOf("Review", "Unpin"), card.actions.map { it.title.toString() })
            if (Build.VERSION.SDK_INT >= 36) assertEquals(Notification.ProgressStyle::class.java.name, card.extras.getString(Notification.EXTRA_TEMPLATE))
        } finally {
            PushNotifications.cancel(app, instance)
            LiveStore(app).forget(instance)
        }
    }
}
