package ai.caudra.android.notifications

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class PushManagerTest {
    private val fields = mapOf("endpoint" to "push", "auth" to "proof", "p256dh" to "public", "instance" to "private")

    @Test fun onlyKnownNotificationDestinationsCanOpen() {
        val chat = NotificationTarget.Chat("self", "ses_example")
        for (prefix in listOf("/", "caudra://", "caudra-dev:///", "caudra-debug://")) {
            assertEquals(chat, notificationTarget("${prefix}n/self/s/ses_example"))
            assertEquals(NotificationTarget.App("ci_watch"), notificationTarget("${prefix}app/ci_watch"))
            assertEquals(NotificationTarget.Inbox, notificationTarget("${prefix}inbox"))
        }
        for (path in listOf("/n/self/s/../", "/n/self/s/a%2Fb", "/n/self/s/id?send=1", "https://inbox", "/app/name/extra", "/settings")) {
            assertNull(notificationTarget(path))
        }
    }

    @Test fun registrationSendsOnlyTheSubscriptionAndLiveVersion() {
        for ((google, kind) in listOf(false to "unifiedpush", true to "fcm")) {
            val body = requireNotNull(subscriptionBody(google, fields::get))
            assertEquals(setOf("endpoint", "auth", "p256dh", "kind", "live"), body.keys().asSequence().toSet())
            assertEquals(kind, body.getString("kind"))
            assertEquals(1, body.getInt("live"))
            assertEquals("public", body.getString("p256dh"))
        }
    }

    @Test fun anEndpointWithoutKeysIsNotASubscription() {
        assertNull(subscriptionBody(false, (fields - "auth")::get))
        assertNull(subscriptionBody(true, (fields + ("p256dh" to " "))::get))
    }

    @Test fun dismissalsNameTheExactNodeSessionAndGeneration() {
        val path = "/api/devices/self/follows/local%2Fremote/a%20b%3Fg%3D0"
        assertEquals(path, followPath("local/remote", "a b?g=0"))
        assertEquals("$path?generation=17", followPath("local/remote", "a b?g=0", 17))
        assertThrows(IllegalArgumentException::class.java) { followPath("..", "session") }
        assertThrows(IllegalArgumentException::class.java) { followPath("node", ".") }
    }
}
