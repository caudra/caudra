package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.network.ServerError
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val HUB = "hub"
private const val LINKED = "linked"
private const val SERVER = "rea"
private const val QUOTA = """{"maximum":{"tokens":10,"cost_micros":20},"attempts":3,"concurrent":1}"""
private const val ACCESS = """{"initiation":"hub","retention":"hub","models":[{"model":"m","account":"a","output_cap":8}],"daily":$QUOTA,"parent":$QUOTA}"""
private const val NO_COMPUTERS_HERE = """{"error":"this server runs no computers","reason":"unavailable"}"""

private class Sent(val path: String, val body: JSONObject?, val seconds: Long?) {
    /** The action, with that of the request inside it, such as `session/start`. */
    val name: String
        get() = body?.let { listOfNotNull(it.getString("action"), it.optJSONObject("request")?.getString("action")).joinToString("/") } ?: path
}

/** A hub with one computer of its own, whose answers a test replaces by name. */
private class FakeHub : HubCall {
    val sent = mutableListOf<Sent>()
    val answers = mutableMapOf<String, suspend (Sent) -> String>()
    var state = "running"
    var boot = 1
    var node = """{"state":"disabled","hub":"$HUB"}"""
    val names get() = sent.map { it.name }

    fun computer(id: String = "c1") = """{"id":"$id","name":"dev","state":"$state","lifecycle":{"kind":"independent","boot":$boot,"revision":${boot * 10}}}"""

    fun turn(revision: Int, status: String = "running", text: String = "hi", started: Int = 1) = """{"view":{"turn":{"host":"$HUB","id":"c1","session":"s1"},"started_ms":$started,
        "status":${if (status == "running") """{"state":"running"}""" else """{"state":"ended","end":{"type":"$status"},"failure":null}"""},
        "events":[{"type":"text","text":"$text"}],"next":$revision,"revision":$revision,"asks":[]}}"""

    fun connected() {
        node = """{"state":"connected","hub":"$HUB","enrollment":4,"boot":1}"""
        answers["funding/inspect"] = { """{"view":{"review":{},"access":$ACCESS,"default_initiation":"hub","default_retention":"hub"}}""" }
    }

    override suspend fun send(method: String, path: String, body: JSONObject?, seconds: Long?): String {
        val call = Sent(path, body, seconds)
        sent += call
        answers[call.name]?.let { return it(call) }
        return when {
            path == "/api/nodes" -> "[]"
            path == "/api/info" -> """{"node_id":"$HUB"}"""
            path == "/api/n/self/computers" -> "[${computer()}]"
            "/stop" in path -> computer().also { state = "stopped" }.let { computer() }
            "/start" in path -> { state = "running"; boot++; computer() }
            call.name == "status" || call.name == "remote/status" -> node
            call.name == "builds" -> """{"view":{"version":"1","revision":"r","archives":[[1]],"url":"u","download":{"state":"idle"}}}"""
            call.name == "archive/list" -> """{"view":{"state":"list","sessions":[],"answering":[]}}"""
            call.name == "session/watch" -> awaitCancellation()
            else -> "{}"
        }
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class ComputersModelTest {
    private val hub = FakeHub()
    private val clocks = MutableStateFlow(emptyMap<String, Long>())

    private fun TestScope.model(): ComputersModel {
        val api = ComputersApi(hub, StandardTestDispatcher(testScheduler))
        return ComputersModel(api, clocks, "Desk", backgroundScope).also { backgroundScope.launch { it.watch() } }
    }

    private fun TestScope.opened(): ComputerControl {
        val model = model()
        runCurrent()
        model.open(SELF_NODE, model.listing(SELF_NODE).computers!!.single())
        runCurrent()
        hub.sent.clear()
        return model.control!!
    }

    private fun changes() = hub.sent.filter { "/st" in it.path || it.name in setOf("enable", "remote/review", "remote/enable") }.map { it.path.substringAfter("computers/") to it }

    @Test fun turningOnARunningComputerStopsEnablesAndStartsIt() = runTest {
        val control = opened()
        control.turnOn()
        assertTrue(control.busy)
        runCurrent()
        assertEquals(listOf("dev/stop?id=c1&boot=1", "_node", "dev/start?id=c1&boot=1"), changes().map { it.first })
        val enable = changes()[1].second.body!!
        assertEquals(listOf("dev", "c1", "1", "10"), listOf("name", "id", "boot", "revision").map { enable.get(it).toString() })
        assertNull(control.refusal)
        assertFalse(control.busy)
        assertEquals(RunState.Running, control.computer?.state)
    }

    @Test fun aRefusedTurnOnStartsTheComputerAgain() = runTest {
        val control = opened()
        hub.answers["enable"] = { throw ServerError(409, """{"error":"the build changed","reason":"changed"}""") }
        control.turnOn()
        runCurrent()
        assertEquals(listOf("dev/stop?id=c1&boot=1", "_node", "dev/start?id=c1&boot=1"), changes().map { it.first })
        assertEquals("changed", control.refusal?.reason)
        assertEquals("running", hub.state)
    }

    @Test fun aRefusedTurnOnLeavesAStoppedComputerStopped() = runTest {
        hub.state = "stopped"
        val control = opened()
        hub.answers["enable"] = { throw ServerError(500, "") }
        control.turnOn()
        runCurrent()
        assertEquals(listOf("_node"), changes().map { it.first })
        assertNotNull(control.refusal)
    }

    @Test fun aComputerThatDoesNotStopIsNeverEnabled() = runTest {
        val control = opened()
        hub.answers["/api/n/self/computers/dev/stop?id=c1&boot=1"] = { throw IOException("late") }
        control.turnOn()
        runCurrent()
        assertEquals(1, changes().size)
        assertEquals("late", control.refusal?.message)
    }

    @Test fun leavingDoesNotStopATurnOnHalfway() = runTest {
        val control = opened()
        val stopped = CompletableDeferred<Unit>()
        hub.answers["/api/n/self/computers/dev/stop?id=c1&boot=1"] = { stopped.await(); hub.state = "stopped"; hub.computer() }
        control.turnOn()
        runCurrent()
        control.rest()
        stopped.complete(Unit)
        runCurrent()
        assertEquals("running", hub.state)
        assertEquals(3, changes().size)
    }

    @Test fun aLinkedComputerIsEnabledFromItsReview() = runTest {
        hub.answers["/api/nodes"] = { """[{"id":"$LINKED","kind":"remote","online":true,"label":"Mac mini","revoked_at":null}]""" }
        hub.answers["/api/n/$LINKED/computers"] = { hub.state = "stopped"; "[${hub.computer()}]" }
        hub.answers["remote/review"] = { """{"review":{"mark":"seen"}}""" }
        val model = model()
        runCurrent()
        model.open(LINKED, model.listing(LINKED).computers!!.single())
        runCurrent()
        hub.sent.clear()
        model.control!!.turnOn()
        runCurrent()
        assertEquals(listOf("remote/review", "remote/enable", "/api/n/$LINKED/computers/dev/start?id=c1&boot=1"), changes().map { it.second.name })
        assertEquals(LINKED, changes()[0].second.body!!.getJSONObject("request").getString("host"))
        assertEquals("seen", changes()[1].second.body!!.getJSONObject("request").getJSONObject("review").getString("mark"))
    }

    @Test fun aLinkedMachineThatDoesNotForwardIsUnreached() = runTest {
        hub.answers["/api/nodes"] = { """[{"id":"$LINKED","kind":"remote","online":true,"revoked_at":null}]""" }
        hub.answers["/api/n/$LINKED/computers"] = { "[${hub.computer()}]" }
        hub.answers["builds"] = { throw ServerError(503, """{"error":"not confirmed","reason":"failed"}""") }
        val model = model()
        runCurrent()
        model.open(LINKED, model.listing(LINKED).computers!!.single())
        runCurrent()
        val control = model.control!!
        assertEquals(NodePhase.Disabled, control.status?.phase)
        assertTrue(control.unreached)
        val answer = """{"view":{"version":"1","revision":"r","archives":[[1]],"url":"u","download":{"state":"idle"}}}"""
        hub.answers["builds"] = { if (it.body!!.isNull("host")) throw ServerError(409, "") else answer }
        control.refresh()
        runCurrent()
        assertNotNull(control.buildsRefusal)
        assertFalse(control.unreached)
        assertNull(control.build)
        hub.answers.remove("builds")
        control.refresh()
        runCurrent()
        assertFalse(control.unreached)
        assertNotNull(control.build)
    }

    @Test fun theHubsOwnComputerIsNeverUnreached() = runTest {
        hub.answers["builds"] = { throw ServerError(503, "") }
        val control = opened()
        assertNotNull(control.buildsRefusal)
        assertFalse(control.unreached)
    }

    @Test fun aHubWithoutComputersSaysSoAndIsNotAskedAgain() = runTest {
        hub.answers["/api/n/self/computers"] = { throw ServerError(404, NO_COMPUTERS_HERE) }
        hub.answers["/api/nodes"] = { throw ServerError(404, "") }
        val model = model()
        runCurrent()
        advanceTimeBy(600_000)
        assertEquals(UNAVAILABLE, model.listing(SELF_NODE).refusal?.reason)
        assertNull(model.machinesRefusal)
        assertEquals(1, hub.names.count { it == "/api/n/self/computers" })
        hub.answers["/api/n/self/computers"] = { throw ServerError(404, "") }
        model.refresh()
        runCurrent()
        assertTrue(model.listing(SELF_NODE).refusal!!.missingRoute)
    }

    @Test fun oneMachineThatFailsLeavesTheOthers() = runTest {
        hub.answers["/api/nodes"] = {
            """[{"id":"$LINKED","kind":"remote","online":true,"revoked_at":null},{"id":"away","kind":"remote","online":false,"revoked_at":null}]"""
        }
        hub.answers["/api/n/$LINKED/computers"] = { throw ServerError(403, """{"error":"not allowed","reason":"scope"}""") }
        val model = model()
        runCurrent()
        assertEquals(1, model.listing(SELF_NODE).computers?.size)
        assertEquals("Not allowed", model.listing(LINKED).refusal?.text)
        assertEquals(Listing(), model.listing("away"))
        assertFalse(hub.names.any { "away" in it })
    }

    @Test fun aClockReadsOnlyItsMachineAgain() = runTest {
        hub.answers["/api/nodes"] = { """[{"id":"$LINKED","kind":"remote","online":true,"revoked_at":null}]""" }
        hub.answers["/api/n/$LINKED/computers"] = { "[]" }
        model()
        runCurrent()
        hub.sent.clear()
        clocks.value = mapOf(LINKED to 2)
        runCurrent()
        assertTrue("/api/n/$LINKED/computers" in hub.names)
        assertFalse("/api/n/self/computers" in hub.names)
    }

    @Test fun aDownloadIsPolledUntilItIsDoneAndOnlyWhileShown() = runTest {
        var state = """{"state":"downloading","progress":{"done_bytes":1}}"""
        hub.answers["builds"] = { """{"view":{"version":"1","revision":"r","archives":[],"url":"u","download":$state}}""" }
        val control = opened()
        advanceTimeBy(2_500)
        assertEquals(2, hub.names.count { it == "builds" })
        assertTrue(hub.sent.none { it.body?.opt("download") == true })
        state = """{"state":"idle"}"""
        advanceTimeBy(10_000)
        assertEquals(3, hub.names.count { it == "builds" })
        control.download()
        control.rest()
        runCurrent()
        assertEquals(listOf(true), hub.sent.drop(3).filter { it.name == "builds" }.map { it.body!!.getBoolean("download") })
    }

    @Test fun aStartThatFailsUnclearlyIsNeverSentAgain() = runTest {
        hub.connected()
        val control = opened()
        hub.answers["session/start"] = { throw IOException("timeout") }
        val access = control.funding!!.access!!
        control.sessions.compose(access)
        val form = control.sessions.draft!!
        form.prompt = "build it"
        form.folder = "shop/"
        control.sessions.start(control.target!!, access, form)
        control.sessions.start(control.target!!, access, form)
        runCurrent()
        advanceTimeBy(600_000)
        assertEquals(1, hub.names.count { it == "session/start" })
        assertTrue(form.unclear)
        assertEquals("build it", form.prompt)
        val request = hub.sent.first { it.name == "session/start" }.body!!.getJSONObject("request")
        assertEquals(listOf("shop", "m", "a", "hub", "read_only", "build it"), listOf("directory", "model", "account", "retention", "access", "prompt").map(request::getString))
        assertEquals(listOf(HUB, "c1", "4", "1"), listOf("host", "id", "enrollment", "boot").map { request.getJSONObject("target").get(it).toString() })
    }

    @Test fun aStartedTurnOpensItsSessionAndLeavesTheListOnceItEnds() = runTest {
        hub.connected()
        val control = opened()
        val end = CompletableDeferred<String>()
        hub.answers["session/start"] = { hub.turn(1) }
        hub.answers["session/watch"] = { end.await() }
        hub.answers["archive/list"] = { """{"view":{"state":"list","sessions":[],"answering":["s1"]}}""" }
        val access = control.funding!!.access!!
        control.sessions.compose(access)
        control.sessions.draft!!.prompt = "go"
        control.sessions.start(control.target!!, access, control.sessions.draft!!)
        runCurrent()
        assertTrue(control.sessions.isAnswering("s1"))
        assertEquals("go", control.sessions.turnOf("s1")?.prompt)
        hub.answers["archive/list"] = { """{"view":{"state":"list","sessions":[],"answering":[]}}""" }
        end.complete(hub.turn(2, "end_turn", " there"))
        runCurrent()
        assertFalse(control.sessions.isAnswering("s1"))
        assertEquals(1, hub.names.count { it == "session/watch" })
        assertTrue(hub.sent.first { it.name == "session/watch" }.seconds!! > 25)
    }

    private fun TestScope.start(control: ComputerControl, servers: Set<String>) {
        val access = control.funding!!.access!!
        control.sessions.compose(access)
        val form = control.sessions.draft!!
        form.prompt = "go"
        form.servers = servers
        control.sessions.start(control.target!!, access, form)
        runCurrent()
    }

    private fun TestScope.resume(control: ComputerControl) {
        val open = control.sessions.opened!!
        open.form.prompt = "more"
        control.sessions.resume(control.target!!, control.funding!!.access!!, open)
        runCurrent()
    }

    private fun servers(action: String): List<JSONArray?> =
        hub.sent.filter { it.name == "session/$action" }.map { it.body!!.getJSONObject("request").optJSONArray("servers") }

    @Test fun pickedServersStayWithTheirSessionThroughLaterTurnsAndClosing() = runTest {
        hub.connected()
        hub.answers["session/start"] = { hub.turn(1, "end_turn") }
        hub.answers["session/continue"] = { hub.turn(2, "end_turn", started = 2) }
        val model = model()
        runCurrent()
        val computer = model.listing(SELF_NODE).computers!!.single()
        model.open(SELF_NODE, computer)
        runCurrent()
        model.show(Page.NewSession)
        start(model.control!!, setOf(SERVER))
        assertEquals("s1", model.route?.session)
        repeat(2) { resume(model.control!!) }
        model.close()
        model.open(SELF_NODE, computer)
        model.show(Page.Session, "s1")
        runCurrent()
        resume(model.control!!)
        assertEquals(listOf("""["$SERVER"]"""), servers("start").map { it.toString() })
        assertEquals(List(3) { """["$SERVER"]""" }, servers("continue").map { it.toString() })
        model.show(Page.Session, "s2")
        assertEquals(emptySet<String>(), model.control!!.sessions.opened!!.form.servers)
    }

    @Test fun aTurnWithoutServersNamesNone() = runTest {
        hub.connected()
        hub.answers["session/start"] = { hub.turn(1, "end_turn") }
        start(opened(), emptySet())
        assertEquals(listOf(null), servers("start"))
    }

    @Test fun serversAreReadFromAConnectedComputerAndAFailureOffersNone() = runTest {
        hub.connected()
        val control = opened()
        hub.answers["servers"] = { """{"hub":"$HUB","state":"servers","names":["$SERVER"]}""" }
        control.readServers()
        assertEquals(listOf(SERVER), control.servers)
        val asked = hub.sent.single { it.name == "servers" }.body!!
        assertEquals(1, asked.getInt("protocol"))
        assertEquals(listOf(HUB, "c1", "4", "1"), listOf("host", "id", "enrollment", "boot").map { asked.getJSONObject("target").get(it).toString() })
        hub.answers["servers"] = { throw ServerError(503, """{"error":"unreachable","reason":"offline"}""") }
        control.readServers()
        assertEquals(emptyList<String>(), control.servers)
    }

    @Test fun aComputerThatIsNotConnectedIsNotAskedForServers() = runTest {
        opened().readServers()
        assertFalse("servers" in hub.names)
    }

    @Test fun openingASessionThatAnswersFollowsItEvenAfterAnEarlierTurnEndedHere() = runTest {
        hub.connected()
        val control = opened()
        val answers = ArrayDeque(listOf(hub.turn(3, "end_turn", "one"), hub.turn(2, "end_turn", "two", started = 2)))
        hub.answers["session/watch"] = { answers.removeFirst() }
        hub.answers["archive/list"] = { """{"view":{"state":"list","sessions":[],"answering":${if (answers.isEmpty()) "[]" else "[\"s1\"]"}}}""" }
        control.sessions.open("s1")
        control.refresh()
        runCurrent()
        assertTrue(answers.isEmpty())
        assertEquals(1, control.sessions.follower.past.size)
        assertFalse(control.sessions.isAnswering("s1"))
    }

    @Test fun keptSessionsReadWithoutTheComputer() = runTest {
        hub.answers["status"] = { throw ServerError(502, """{"error":"unreachable","reason":"offline"}""") }
        val entry = """{"enrollment":4,"session":"s1","title":"Fix","model":"m","updated_at":9,"turns":1,"incomplete":false}"""
        hub.answers["archive/list"] = { call ->
            val before = call.body!!.getJSONObject("request").isNull("before")
            """{"view":{"state":"list","sessions":[${if (before) entry else ""}],"answering":[]}}"""
        }
        hub.answers["archive/read"] = { """{"view":{"state":"transcript","incomplete":false,"revision":1,"next":null,"items":[{"id":"1","partial":false,"content":{"user":{"text":"q"}}}]}}""" }
        val control = opened()
        control.sessions.open("s1")
        runCurrent()
        assertNull(control.target)
        assertEquals("Unreachable", control.statusRefusal?.text)
        assertEquals("Fix", control.sessions.opened?.entry?.title)
        assertEquals(1, control.sessions.opened?.transcript?.blocks?.size)
        assertEquals(HUB, hub.sent.first { it.name == "archive/read" }.body!!.getJSONObject("request").getString("host"))
    }

    @Test fun removingAccessSendsTheReviewAlone() = runTest {
        hub.connected()
        val control = opened()
        hub.answers["models"] = { """{"choices":[]}""" }
        hub.answers["funding/disable"] = { """{"view":{"review":{},"access":null,"default_initiation":"hub","default_retention":"hub"}}""" }
        control.chooseModels()
        runCurrent()
        hub.answers["funding/inspect"] = hub.answers.getValue("funding/disable")
        control.allow(control.access!!, null)
        runCurrent()
        assertFalse(hub.sent.first { it.name == "funding/disable" }.body!!.getJSONObject("request").has("access"))
        assertNull(control.funding?.access)
    }

    @Test fun closingForgetsPromptsAndStopsFollowing() = runTest {
        hub.connected()
        val model = model()
        runCurrent()
        model.open(SELF_NODE, model.listing(SELF_NODE).computers!!.single())
        runCurrent()
        model.show(Page.Session, "s1")
        model.control!!.sessions.follower.attach("s1")
        runCurrent()
        assertEquals(Route(SELF_NODE, "c1", "dev", Page.Session, "s1"), Route.restore(model.route!!.save()))
        assertTrue(model.back())
        assertEquals(Page.Computer, model.route?.page)
        assertTrue(model.back())
        assertNull(model.control)
        assertFalse(model.back())
        hub.sent.clear()
        advanceTimeBy(600_000)
        assertTrue(hub.names.none { it == "session/watch" })
    }
}
