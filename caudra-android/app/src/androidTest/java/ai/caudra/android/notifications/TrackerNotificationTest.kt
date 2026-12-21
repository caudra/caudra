package ai.caudra.android.notifications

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
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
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
private const val PUSH_SPACING_MS = 650L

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
    private var nextPush = 0L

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

    @Test fun promotionSurvivesASecondTrackerAndItsRemoval() {
        val expected = InstrumentationRegistry.getArguments().getString("expectPromoted")?.toBooleanStrictOrNull()
        val allowed = Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications()
        if (expected == true) assertTrue(allowed) else assumeTrue(allowed)
        post(FIRST)
        val single = await("single") { first in it }.getValue(first)
        assertNull(single.group)
        if (expected == true) assertTrue(single.hasPromotableCharacteristics()) else assumeTrue(single.hasPromotableCharacteristics())
        val promoted = single.flags and Notification.FLAG_PROMOTED_ONGOING != 0
        if (expected != null) assertEquals(expected, promoted)
        post(SECOND, state = "blocked")
        val combined = combined()
        assertNull(combined.group)
        assertNull(combined.sortKey)
        assertFalse(combined.isSummary)
        assertTrue(combined.hasPromotableCharacteristics())
        if (promoted) assertTrue(combined.flags and Notification.FLAG_PROMOTED_ONGOING != 0)
        assertEquals("2 active sessions", combined.extras.getString(Notification.EXTRA_TITLE))
        assertEquals("1 waiting for you", combined.extras.getString(Notification.EXTRA_TEXT))
        assertEquals(Notification.VISIBILITY_PRIVATE, combined.visibility)
        assertEquals("2 active sessions", combined.publicVersion.extras.getString(Notification.EXTRA_TITLE))
        assertNull(combined.publicVersion.extras.getCharSequence(Notification.EXTRA_BIG_TEXT))
        assertTrue(combined.publicVersion.actions.isNullOrEmpty())
        assertEquals(Notification.BigTextStyle::class.java.name, combined.extras.getString(Notification.EXTRA_TEMPLATE))
        assertEquals(open(SECOND), combined.actions.first().actionIntent)
        assertEquals(single.contentIntent, combined.actions.last().actionIntent)
        assertNotNull(combined.contentIntent)
        assertNotEquals(single.contentIntent, combined.contentIntent)
        assertNotNull(combined.deleteIntent)
        val list = runBlocking { TrackerDeck.sessions(app).first() }
        assertEquals(listOf(SECOND, FIRST), list.map { it.snapshot.session })
        assertTrue(list.first().waiting)
        post(SECOND, rev = 3)
        await("attention resolved") { it[ACTIVE_TAG]?.extras?.getString(Notification.EXTRA_TEXT) == "All working" }
        post(SECOND, state = "ended", rev = 4)
        val remaining = await("single after end") { it.keys == setOf(first) }.getValue(first)
        assertDetailed(remaining)
        assertEquals(single.contentIntent, remaining.contentIntent)
        assertEquals(single.actions.last().actionIntent, remaining.actions.last().actionIntent)
        assertNull(remaining.group)
        if (promoted) assertTrue(remaining.flags and Notification.FLAG_PROMOTED_ONGOING != 0)
    }

    @Test fun twoVisibleSessionsStayInPlaceUntilAnotherNeedsAttention() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val original = store.previews
        try {
            store.previews = Previews.Full
            post(FIRST, steps = false)
            post(SECOND)
            post(THIRD)
            val initial = await("more sessions") { it[ACTIVE_TAG]?.extras?.getString(Notification.EXTRA_SUB_TEXT) == "+1 more" }.getValue(ACTIVE_TAG)
            assertEquals(listOf(open(FIRST), open(SECOND)), initial.actions.map { it.actionIntent })
            assertEquals("Private first\n2 subagents · 1 shell\nPrivate second · Step 1/1\n▶  $PRIVATE_STEP", initial.summary)
            post(FIRST, rev = 3)
            val changed = await("new steps") { it[ACTIVE_TAG]?.summary?.count { mark -> mark == '▶' } == 2 }.getValue(ACTIVE_TAG)
            assertEquals(listOf(open(FIRST), open(SECOND)), changed.actions.map { it.actionIntent })
            post(THIRD, rev = 3, state = "blocked")
            val attention = await("priority") { it[ACTIVE_TAG]?.summary?.startsWith("Private third · Review") == true }.getValue(ACTIVE_TAG)
            assertEquals(listOf(open(THIRD), open(FIRST)), attention.actions.map { it.actionIntent })
            assertFalse(SECOND in attention.summary)
            assertEquals("1 waiting for you · +1 more", attention.extras.getString(Notification.EXTRA_SUB_TEXT))
            store.previews = Previews.Hidden
            post(THIRD, rev = 4, state = "blocked")
            val hidden = await("counts only") { it[ACTIVE_TAG]?.summary?.startsWith("1. Needs your approval") == true }.getValue(ACTIVE_TAG)
            assertFalse("Private" in hidden.summary)
            assertTrue("0 of 1 done" in hidden.summary)
            assertFalse('▶' in hidden.summary)
            assertEquals(listOf("Open 1", "Open 2"), hidden.actions.map { it.title.toString() })
            send(hidden.deleteIntent)
            await("all dismissed") { it.isEmpty() }
            assertEquals(setOf(FIRST, SECOND, THIRD), pending().map { it.session }.toSet())
        } finally {
            store.previews = original
        }
    }

    private val Notification.summary get() = extras.getCharSequence(Notification.EXTRA_BIG_TEXT).toString()

    @Test fun restrictedPreviewsCoverSingleAndCombinedUpdatesAndTheirActions() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val original = store.previews
        try {
            store.previews = Previews.Titles
            post(FIRST, title = "Build")
            val single = await("title only") { first in it }.getValue(first)
            assertEquals("Build", single.extras.getString(Notification.EXTRA_TITLE))
            assertEquals("Step 1 of 1", single.extras.getString(Notification.EXTRA_TEXT))
            post(SECOND, title = "Deploy")
            val titles = combined()
            assertTrue("Build" in titles.summary && "Deploy" in titles.summary)
            assertFalse(PRIVATE_STEP in titles.summary)
            assertEquals(listOf("Build", "Deploy"), titles.actions.map { it.title.toString() })
            store.previews = Previews.Hidden
            post(SECOND, state = "ended", rev = 3)
            val hidden = await("hidden survivor") { it.keys == setOf(first) }.getValue(first)
            assertFalse("Build" in hidden.extras.getString(Notification.EXTRA_TITLE).orEmpty())
            assertEquals("Step 1 of 1", hidden.extras.getString(Notification.EXTRA_TEXT))
            assertEquals(single.contentIntent, hidden.contentIntent)
        } finally {
            store.previews = original
        }
    }

    @Test fun compactStepsPreserveGapsAndCancellationAndNumberAmbiguousActions() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val original = store.previews
        try {
            store.previews = Previews.Full
            val partial = JSONObject("""{"first":13,"done":14,"cancelled":1,"total":42,"focus":15,"items":[
                {"text":"Build","status":"completed"},{"text":"Upload","status":"cancelled"},
                {"text":"**Verify**","status":"in_progress"},{"text":"Publish","status":"pending"}]}""")
            val next = JSONObject("""{"first":0,"done":0,"cancelled":0,"total":1,"focus":0,"items":[{"text":"Run","status":"pending"}]}""")
            post(FIRST, title = "**Release**", todos = partial)
            post(SECOND, title = "Muse", todos = next)
            val card = combined()
            assertEquals(listOf("Release", "Muse"), card.actions.map { it.title.toString() })
            assertEquals("Release · Step 16/42\n…●×▶○…  Verify\nMuse · Next 1/1\n○  Run", card.summary)
            post(SECOND, rev = 3, title = "Release", todos = next)
            val duplicate = await("same name") { it[ACTIVE_TAG]?.summary?.startsWith("1. Release") == true }.getValue(ACTIVE_TAG)
            assertEquals(listOf("Open 1", "Open 2"), duplicate.actions.map { it.title.toString() })
            assertEquals(listOf(open(FIRST), open(SECOND)), duplicate.actions.map { it.actionIntent })
        } finally {
            store.previews = original
        }
    }

    private fun open(session: String, owner: String = instance) = PushNotifications.openIntent(app, "caudra://n/$NODE/s/$session", owner)

    @Test fun oldCombinedSwipeOnlyDismissesItsOwnGenerations() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        post(FIRST)
        post(SECOND)
        val swipe = combined().deleteIntent
        post(SECOND, generation = GENERATION + 1)
        val updated = combined()
        assertNotEquals(swipe, updated.deleteIntent)
        send(swipe)
        val survivor = await("replaced follow survived") { it.keys == setOf(second) }.getValue(second)
        assertDetailed(survivor)
        assertEquals(listOf(Unfollow(instance, NODE, FIRST, GENERATION)), pending())
        assertTrue(store.record(instance, NODE, SECOND)!!.following)
        post(FIRST, rev = 3)
        assertEquals(setOf(second), active().keys)
    }

    @Test fun savedStepsRespectCountsOnlyWhenOpeningActiveSessions() {
        assumeTrue(Build.VERSION.SDK_INT >= 36)
        val original = store.previews
        fun tracked() = runBlocking { TrackerDeck.sessions(app).first().single { it.instance == instance } }
        try {
            store.previews = Previews.Full
            post(FIRST)
            assertEquals(PRIVATE_STEP, tracked().progress?.current?.text)
            store.previews = Previews.Hidden
            val hidden = tracked()
            assertNull(hidden.progress)
            assertEquals("Step 1 of 1", hidden.text.text)
        } finally {
            store.previews = original
        }
    }

    @Test fun combinedExpiryRestoresTheDetailedSurvivorWithoutUnpinning() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        post(FIRST)
        post(SECOND, until = System.currentTimeMillis() / 1000 + 4)
        val combined = combined()
        val survivor = await("combined expiry") { it.keys == setOf(first) }.getValue(first)
        assertTrue(survivor.timeoutAfter > combined.timeoutAfter)
        assertDetailed(survivor)
        assertTrue(store.record(instance, NODE, SECOND)!!.following)
        assertTrue(pending().isEmpty())
    }

    @Test fun sameSessionOnTwoComputersStaysDistinctAndForgettingOneRestoresTheOther() {
        assumeTrue(Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications())
        val other = "trackers-${UUID.randomUUID()}"
        try {
            post(FIRST)
            post(FIRST, owner = other, state = "blocked")
            val card = combined()
            assertEquals(listOf(open(FIRST, other), open(FIRST)), card.actions.map { it.actionIntent })
            val rows = runBlocking { TrackerDeck.sessions(app).first() }
            assertEquals(listOf(other, instance), rows.map { it.instance })
            assertFalse(TrackerDeck.review(app, rows.first().copy(snapshot = rows.first().snapshot.copy(url = "/n/self/s/other"))))
            store.forget(other)
            val survivor = await("computer removed") { it.keys == setOf(first) }.getValue(first)
            assertDetailed(survivor)
            assertFalse(TrackerDeck.review(app, rows.first()))
            TrackerDeck.unpin(app, rows.first())
            assertTrue(store.record(instance, NODE, FIRST)!!.following)
            assertTrue(pending().isEmpty())
        } finally {
            PushNotifications.cancel(app, other)
            store.forget(other)
        }
    }

    private fun combined() = await("combined") { it.keys == setOf(ACTIVE_TAG) }.getValue(ACTIVE_TAG)

    @Test fun expandableFallbackRetainsReviewAndUnpinAndRestoresTheDetailedTracker() {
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
        val survivor = await("unpin") { it.keys == setOf(first) && it[first]?.group == null }.getValue(first)
        assertEquals(working.contentIntent, survivor.contentIntent)
        assertEquals(working.deleteIntent, survivor.deleteIntent)
        assertEquals(working.actions.last().actionIntent, survivor.actions.last().actionIntent)
        assertDetailed(survivor)
        assertEquals(listOf(Unfollow(instance, NODE, SECOND, GENERATION)), pending())
        post(SECOND, rev = 3)
        assertFalse(store.record(instance, NODE, SECOND)!!.following)
        assertEquals(setOf(first), active().keys)
    }

    @Test fun childExpiryRestoresTheSurvivorWithoutUnfollowingEitherSession() {
        assumeTrue(Build.VERSION.SDK_INT >= 26)
        val grouped = group(shortLived = true)
        val summary = grouped.values.single { it.isSummary }
        assertTrue(summary.timeoutAfter > grouped.getValue(second).timeoutAfter)
        val survivor = await("expiry") { it.keys == setOf(first) && it[first]?.group == null }.getValue(first)
        assertDetailed(survivor)
        assertTrue(survivor.timeoutAfter < grouped.getValue(first).timeoutAfter)
        assertTrue(pending().isEmpty())
        assertTrue(store.record(instance, NODE, SECOND)!!.following)
        LiveCards.disarm(app, instance, NODE, FIRST)
        await("disarm") { it.isEmpty() }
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
        val fresh = await("rearmed") { it.keys == setOf(first) }.getValue(first)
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
        assertNull(single.group)
        assertDetailed(single)
        post(SECOND, state = "blocked", until = if (shortLived) System.currentTimeMillis() / 1000 + 4 else expires)
        return await("fallback group") { cards -> cards.size == 3 && cards.values.all { it.group != null } }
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
        owner: String = instance, steps: Boolean = true, title: String = "Private $session", todos: JSONObject? = null,
    ) {
        pacePush()
        LiveCards.arm(app, owner, NODE, session, generation)
        val payload = JSONObject().put("kind", "live").put("v", 1).put("node", NODE).put("session", session)
            .put("name", title).put("url", "caudra://n/$NODE/s/$session").put("state", state).put("reason", "permission")
            .put("gen", generation).put("rev", rev).put("expires", until).put("subagents", 2)
        if (steps) payload.put("todos", todos ?: JSONObject("""{"items":[{"text":"$PRIVATE_STEP","status":"in_progress"}],"first":0,"done":0,"cancelled":0,"total":1,"focus":0}"""))
        else payload.put("shells", 1)
        LiveCards.receive(app, payload, owner)
    }

    private fun assertDetailed(card: Notification) {
        if (card.group == null) assertNull(card.sortKey)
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

    private fun active() = manager.activeNotifications.filter { it.tag == ACTIVE_TAG || it.tag?.startsWith("$instance:") == true }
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
