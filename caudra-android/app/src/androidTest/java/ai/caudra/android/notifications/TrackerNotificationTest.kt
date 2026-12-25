package ai.caudra.android.notifications

import ai.caudra.push.LIVE_GROUP
import ai.caudra.push.LiveCards
import ai.caudra.push.LiveStore
import ai.caudra.push.Previews
import ai.caudra.push.PushNotifications
import ai.caudra.push.Unfollow
import ai.caudra.push.liveTag
import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import androidx.test.platform.app.InstrumentationRegistry
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test

private const val LOG = "TrackerTest"
private const val PROMOTION = "POST_PROMOTED_NOTIFICATIONS"
private const val NODE = "self"
private const val GENERATION = 11L
private const val FIRST = "first"
private const val SECOND = "second"
private const val THIRD = "third"
private const val PRIVATE_STEP = "Private task"
private const val PUSH_SPACING_MS = 1_000L
private var nextPush = 0L

class TrackerNotificationTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext
    private val manager = app.getSystemService(NotificationManager::class.java)
    private val store = LiveStore(app)
    private val instance = "trackers-${UUID.randomUUID()}"
    private val first = liveTag(instance, NODE, FIRST)
    private val second = liveTag(instance, NODE, SECOND)
    private val expires = System.currentTimeMillis() / 1000 + 300
    private var restoreMode: String? = null

    @Before fun grantNotifications() {
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(app.packageName, Manifest.permission.POST_NOTIFICATIONS)
    }

    @After fun cleanup() {
        try {
            PushNotifications.cancel(app, instance)
            store.forget(instance)
        } finally {
            restoreMode?.let { mode ->
                appOps("set", mode)
                assertTrue(manager.canPostPromotedNotifications())
            }
        }
    }

    @Test fun threeSessionsHaveTheirOwnLiveUpdateAndTheOthersShareAGroup() {
        val expected = InstrumentationRegistry.getArguments().getString("expectPromoted")?.toBooleanStrictOrNull()
        val allowed = Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications()
        if (expected == true) assertTrue(allowed) else assumeTrue(allowed)
        val names = (1..5).map { "session$it" }
        val tags = names.map { liveTag(instance, NODE, it) }
        names.take(3).forEach { post(it) }
        val three = await("three") { it.keys == tags.take(3).toSet() }
        three.values.forEach(::assertDetailed)
        if (expected == true) assertTrue(three.values.all { it.flags and Notification.FLAG_PROMOTED_ONGOING != 0 })
        assertEquals(3, three.values.map { it.contentIntent }.distinct().size)
        post(names[3])
        await("a fourth") { it.grouped() == setOf(tags[3]) && it.pins() == tags.take(3).toSet() && LIVE_GROUP in it }
        post(names[4])
        val five = await("a group") { it.size == 6 && it.grouped() == tags.drop(3).toSet() && it.pins() == tags.take(3).toSet() }
        assertEquals("2 live sessions", five.getValue(LIVE_GROUP).extras.getString(Notification.EXTRA_TITLE))
        assertTrue(five.getValue(LIVE_GROUP).isSummary)
        five.getValue(tags[4]).let(::assertDetailed)
        post(names[4], rev = 3, state = "blocked")
        val waiting = await("the waiting one") { tags[4] in it.pins() && it.pins().size == 3 && it.grouped().size == 2 }
        assertTrue(tags[3] in waiting.grouped())
        assertDetailed(waiting.getValue(waiting.grouped().first { it != tags[3] }))
        val left = names.first { liveTag(instance, NODE, it) in waiting.pins() && it != names[4] }
        pacePush()
        send(waiting.getValue(liveTag(instance, NODE, left)).deleteIntent)
        val four = await("one moves up") { it.size == 5 && it.pins().size == 3 && it.grouped().size == 1 }
        if (expected == true) assertTrue(four.filterKeys { it in four.pins() }.values.all { it.flags and Notification.FLAG_PROMOTED_ONGOING != 0 })
        assertEquals(listOf(Unfollow(instance, NODE, left, GENERATION)), pending())
    }

    @Test fun hubsShareThePinnedPlacesAndForgettingOneFreesThem() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val other = "trackers-${UUID.randomUUID()}"
        try {
            listOf(FIRST, SECOND, THIRD).forEach { post(it, owner = other) }
            post(FIRST)
            post(SECOND)
            await("another hub") { it.grouped() == setOf(first, second) }
            PushNotifications.cancel(app, other)
            store.forget(other)
            val survivors = await("hub removed") { it.keys == setOf(first, second) && it.pins() == it.keys }
            survivors.values.forEach(::assertDetailed)
            assertTrue(pending().isEmpty())
        } finally {
            PushNotifications.cancel(app, other)
            store.forget(other)
        }
    }

    @Test fun aCardWhoseLastUpdateAndroidDroppedStillCounts() {
        group()
        store.update(instance, NODE, SECOND) { it!!.copy(rev = 3) }
        post(FIRST, rev = 3)
        assertEquals(setOf(first, second, LIVE_GROUP), active().keys)
        assertEquals("2 live sessions", active().getValue(LIVE_GROUP).extras.getString(Notification.EXTRA_TITLE))
    }

    @Test fun previewsLimitWhatEachLiveUpdateShows() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val original = store.previews
        try {
            store.previews = Previews.Titles
            post(FIRST, title = "Build")
            val titles = await("title only") { first in it }.getValue(first)
            assertEquals("Build", titles.extras.getString(Notification.EXTRA_TITLE))
            assertEquals("Step 1 of 1", titles.extras.getString(Notification.EXTRA_TEXT))
            store.previews = Previews.Hidden
            post(SECOND, title = "Deploy")
            val hidden = await("hidden") { second in it }.getValue(second)
            assertFalse("Deploy" in hidden.extras.getString(Notification.EXTRA_TITLE).orEmpty())
            assertEquals("Step 1 of 1", hidden.extras.getString(Notification.EXTRA_TEXT))
        } finally {
            store.previews = original
        }
    }

    @Test fun expandableFallbackKeepsReviewAndUnpinOnEachCard() {
        val cards = group()
        val working = cards.getValue(first)
        val waiting = cards.getValue(second)
        val summary = cards.values.single { it.isSummary }
        assertNotNull(summary.group)
        assertEquals(summary.group, working.group)
        assertEquals(summary.group, waiting.group)
        assertTrue(requireNotNull(waiting.sortKey) < requireNotNull(working.sortKey))
        assertEquals(waiting.contentIntent, summary.contentIntent)
        assertEquals("2 live sessions", summary.extras.getString(Notification.EXTRA_TITLE))
        assertEquals("1 waiting for you", summary.extras.getString(Notification.EXTRA_TEXT))
        assertEquals(Notification.VISIBILITY_PRIVATE, summary.visibility)
        assertEquals("2 live sessions", summary.publicVersion.extras.getString(Notification.EXTRA_TITLE))
        assertNotEquals(working.contentIntent, waiting.contentIntent)
        assertNotEquals(working.deleteIntent, waiting.deleteIntent)
        assertDetailed(working)
        assertDetailed(waiting)
        send(waiting.actions.last().actionIntent)
        val survivor = await("unpin") { it.keys == setOf(first, LIVE_GROUP) }.getValue(first)
        assertEquals(working.contentIntent, survivor.contentIntent)
        assertEquals(working.deleteIntent, survivor.deleteIntent)
        assertEquals(working.actions.last().actionIntent, survivor.actions.last().actionIntent)
        assertDetailed(survivor)
        assertEquals(listOf(Unfollow(instance, NODE, SECOND, GENERATION)), pending())
        post(SECOND, rev = 3)
        assertFalse(store.record(instance, NODE, SECOND)!!.following)
        assertEquals(setOf(first, LIVE_GROUP), active().keys)
    }

    @Test fun childExpiryLeavesTheSurvivorWithoutUnfollowingEitherSession() {
        assumeTrue(Build.VERSION.SDK_INT >= 26)
        val grouped = group(shortLived = true)
        val survivor = await("expiry") { it.keys == setOf(first, LIVE_GROUP) }.getValue(first)
        assertDetailed(survivor)
        assertTrue(pending().isEmpty())
        assertTrue(store.record(instance, NODE, SECOND)!!.following)
        post(FIRST, rev = 3, until = System.currentTimeMillis() / 1000 + 4)
        await("last expiry") { it.isEmpty() }
    }

    @Test fun androidForwardsGroupRemovalToEachGenerationAndOldDeletesCannotUnpinANewFollow() {
        assumeTrue(Build.VERSION.SDK_INT >= 26)
        val grouped = group()
        val oldDelete = grouped.getValue(first).deleteIntent
        val summary = grouped.entries.single { it.value.isSummary }
        pacePush()
        manager.notify(summary.key, 0, Notification.Builder.recoverBuilder(app, summary.value).setTimeoutAfter(500).build())
        await("system group removal") { it.isEmpty() && pending().size == 2 }
        assertEquals(setOf(FIRST, SECOND).map { Unfollow(instance, NODE, it, GENERATION) }.toSet(), pending().toSet())
        post(FIRST, generation = GENERATION + 1, rev = 1)
        val fresh = await("rearmed") { it.keys == setOf(first, LIVE_GROUP) }.getValue(first)
        assertNotEquals(oldDelete, fresh.deleteIntent)
        send(oldDelete)
        assertTrue(store.record(instance, NODE, FIRST)!!.following)
        assertEquals(fresh.deleteIntent, active().getValue(first).deleteIntent)
        assertEquals(2, pending().size)
    }

    private fun group(shortLived: Boolean = false): Map<String, Notification> {
        if (Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications()) {
            assumeTrue("Cannot change promotion while other live cards are active", manager.activeNotifications.none { it.notification.channelId == "caudra.live" })
            val mode = appOps("get")
            restoreMode = Regex("Uid mode: $PROMOTION: (\\w+)").find(mode)?.groupValues?.get(1) ?: "default"
            appOps("set", "ignore")
            assertFalse(manager.canPostPromotedNotifications())
        }
        post(FIRST)
        val single = await("fallback single") { first in it }.getValue(first)
        assertDetailed(single)
        post(SECOND, state = "blocked", until = if (shortLived) System.currentTimeMillis() / 1000 + 4 else expires)
        return await("fallback group") { cards -> cards.size == 3 && cards.grouped() == setOf(first, second) && cards.getValue(LIVE_GROUP).extras.getString(Notification.EXTRA_TITLE) == "2 live sessions" }
    }

    private fun appOps(command: String, mode: String = ""): String {
        val output = instrumentation.uiAutomation.executeShellCommand("cmd appops $command --uid ${app.packageName} $PROMOTION $mode")
        return ParcelFileDescriptor.AutoCloseInputStream(output).bufferedReader().use { it.readText() }
    }

    private fun pacePush() {
        val throttle = nextPush - SystemClock.elapsedRealtime()
        if (throttle > 0) SystemClock.sleep(throttle)
        nextPush = SystemClock.elapsedRealtime() + PUSH_SPACING_MS
    }

    private fun post(
        session: String, generation: Long = GENERATION, rev: Long = 2, state: String = "working", until: Long = expires,
        owner: String = instance, title: String = "Private $session",
    ) {
        pacePush()
        LiveCards.arm(app, owner, NODE, session, generation)
        val payload = JSONObject().put("kind", "live").put("v", 1).put("node", NODE).put("session", session)
            .put("name", title).put("url", "caudra://n/$NODE/s/$session").put("state", state).put("reason", "permission")
            .put("gen", generation).put("rev", rev).put("expires", until).put("subagents", 2)
            .put("todos", JSONObject("""{"items":[{"text":"$PRIVATE_STEP","status":"in_progress"}],"first":0,"done":0,"cancelled":0,"total":1,"focus":0}"""))
        LiveCards.receive(app, payload, owner)
    }

    private fun assertDetailed(card: Notification) {
        assertTrue(card.flags and Notification.FLAG_ONGOING_EVENT != 0)
        assertEquals(Notification.VISIBILITY_PRIVATE, card.visibility)
        assertEquals("Step 1 of 1", card.publicVersion.extras.getString(Notification.EXTRA_TEXT))
        assertFalse(card.publicVersion.extras.getString(Notification.EXTRA_TITLE).orEmpty().contains("Private"))
        assertEquals(if (store.previews == Previews.Full) "Step 1 of 1: $PRIVATE_STEP" else "Step 1 of 1", card.extras.getString(Notification.EXTRA_TEXT))
        assertTrue(card.extras.getString(Notification.EXTRA_SUB_TEXT).orEmpty().contains("2 subagents"))
        if (Build.VERSION.SDK_INT >= 36) assertEquals(Notification.ProgressStyle::class.java.name, card.extras.getString(Notification.EXTRA_TEMPLATE))
        assertNotNull(card.deleteIntent)
        assertNotNull(card.contentIntent)
        assertEquals(listOf("Review", "Unpin"), card.actions.map { it.title.toString() })
        assertEquals(card.contentIntent, card.actions.first().actionIntent)
    }

    private fun send(intent: PendingIntent) {
        val received = CountDownLatch(1)
        intent.send(app, 0, null, { _, _, _, _, _ -> received.countDown() }, null)
        assertTrue(received.await(5, TimeUnit.SECONDS))
    }

    private val Notification.isSummary get() = flags and Notification.FLAG_GROUP_SUMMARY != 0

    private fun Map<String, Notification>.pins() = filterValues { it.extras.getBoolean(Notification.EXTRA_REQUEST_PROMOTED_ONGOING) }.keys

    private fun Map<String, Notification>.grouped() = filterValues { it.group != null && !it.isSummary }.keys

    private fun active() = manager.activeNotifications.filter { it.tag == LIVE_GROUP || it.tag?.startsWith("$instance:") == true }
        .associate { requireNotNull(it.tag) to it.notification }

    private fun pending() = store.pendingUnfollows().filter { it.instance == instance }

    private fun await(label: String, ready: (Map<String, Notification>) -> Boolean): Map<String, Notification> {
        val deadline = SystemClock.elapsedRealtime() + 15_000
        var cards = active()
        while (!ready(cards) && SystemClock.elapsedRealtime() < deadline) {
            instrumentation.waitForIdleSync()
            cards = active()
        }
        val evidence = cards.values.map { card ->
            val promoted = Build.VERSION.SDK_INT >= 36 && card.flags and Notification.FLAG_PROMOTED_ONGOING != 0
            val eligible = Build.VERSION.SDK_INT >= 36 && card.hasPromotableCharacteristics()
            "grouped=${card.group != null} summary=${card.isSummary} eligible=$eligible promoted=$promoted actions=${card.actions?.size ?: 0}"
        }
        val message = "API ${Build.VERSION.SDK_INT} $label: $evidence"
        Log.i(LOG, message)
        assertTrue(message, ready(cards))
        return cards
    }
}
