package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.network.ServerError
import org.json.JSONException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private const val COMPUTER = """{"id":"c1","name":"my dev","state":"running","lifecycle":{"kind":"independent","boot":3,"revision":7,"x":1},"cpus":2}"""

class ComputerWireTest {
    @Test fun computersKeepTheirFenceAndUnknownValuesStayUnknown() {
        val rows = parseComputers(
            """[$COMPUTER,{"id":"c2","name":"old","state":"stopped"},{"id":"c3","name":"new","state":"hibernating","lifecycle":{"kind":"clustered","boot":1,"revision":1}}]""",
        )
        assertEquals(Computer("c1", "my dev", RunState.Running, Lifecycle(ComputerKind.Independent, 3, 7)), rows[0])
        assertEquals("/api/n/self/computers/my%20dev/stop?id=c1&boot=3", actionPath(SELF_NODE, rows[0], "stop"))
        assertTrue(rows[0].canRunCaudra)
        assertEquals("/api/n/node/computers/old/start", actionPath("node", rows[1], "start"))
        assertFalse(rows[1].hasSessions)
        assertEquals(RunState.Unknown, rows[2].state)
        assertFalse(rows[2].up || rows[2].canRunCaudra)
    }

    @Test fun onlyTheKindsThatKeepTheirDiskRunCaudra() {
        fun kind(wire: String) = parseComputer("""{"id":"c","name":"c","state":"paused","lifecycle":{"kind":"$wire","boot":1,"revision":1}}""")
        assertEquals(listOf(true, true, false, false), listOf("independent", "linked", "disposable", "draft").map { kind(it).canRunCaudra })
        assertEquals(listOf(true, true, true, false), listOf("independent", "linked", "disposable", "draft").map { kind(it).hasSessions })
        assertTrue(kind("linked").up)
    }

    @Test fun offlineMachinesStayAndRevokedOnesGo() {
        val machines = parseMachines(
            """[{"id":"hub","kind":"local","online":true},{"id":"a","kind":"remote","online":false,"label":"Mac mini","revoked_at":null},
            {"id":"b","kind":"remote","online":true,"label":"","revoked_at":null,"scopes":[]},{"id":"c","kind":"remote","online":true,"revoked_at":5}]""",
        )
        assertEquals(listOf(Machine("a", "Mac mini", false), Machine("b", "b", true)), machines)
    }

    @Test fun everyNodeStateParses() {
        for (phase in NodePhase.entries.filter { it != NodePhase.Unknown }) {
            val status = parseStatus("""{"state":"${phase.wire}","hub":"hub","enrollment":4,"boot":9,"archive_sha256":[0,255],"later":true}""")
            assertEquals(phase, status.phase)
            assertEquals(4L, status.enrollment)
            assertEquals(if (phase == NodePhase.Connected) 9L else null, status.boot)
            assertEquals("00ff", status.archive?.text)
            assertFalse(status.repair)
        }
        assertEquals(NodeStatus(NodePhase.Disabled, "hub"), parseStatus("""{"state":"disabled","hub":"hub"}"""))
        assertEquals(NodePhase.Unknown, parseStatus("""{"state":"migrating","hub":"hub","repair":true}""").phase)
        assertThrows(JSONException::class.java) { parseStatus("""{"state":"connected","hub":"hub","enrollment":4}""") }
    }

    @Test fun buildsTellTheirDownload() {
        fun download(json: String) = parseBuilds("""{"view":{"version":"1","revision":"abc","archives":[[1,2]],"url":"https://x","download":$json}}""")
        assertEquals(NodeBuilds("1", "abc", listOf(Digest(listOf(1, 2))), "https://x", Download.Idle), download("""{"state":"idle"}"""))
        assertEquals(Download.Failed("disk full"), download("""{"state":"failed","error":"disk full"}""").download)
        assertEquals(
            Download.Running(Progress(5, null, null, null)),
            download("""{"state":"downloading","progress":{"phase":"downloading","done_bytes":5,"total_bytes":null,"bytes_per_second":null,"seconds_left":null}}""").download,
        )
        assertEquals(Download.Idle, download("""{"state":"verifying"}""").download)
    }

    @Test fun serverNamesParseAndAnAnswerWithoutThemHasNone() {
        assertEquals(listOf("files", "rea"), parseServers("""{"hub":"h","state":"servers","names":["files","rea"]}"""))
        assertEquals(emptyList<String>(), parseServers("""{"hub":"h","state":"servers","names":[]}"""))
        assertEquals(emptyList<String>(), parseServers("{}"))
    }

    @Test fun accessSurvivesTheRoundTrip() {
        val quota = """{"maximum":{"tokens":10,"cost_micros":20},"attempts":3,"concurrent":1}"""
        val access = """{"initiation":"guest","retention":"hub","models":[{"model":"m","account":"a","output_cap":8}],"daily":$quota,"parent":$quota}"""
        val funding = parseFunding("""{"view":{"review":{"mark":[1]},"access":$access,"default_initiation":"hub","default_retention":"guest_only"}}""")
        val again = parseFunding("""{"view":{"review":{"mark":[1]},"access":${funding.access?.json},"default_initiation":"hub","default_retention":"guest_only"}}""")
        assertEquals(funding.access, again.access)
        assertEquals("""{"mark":[1]}""", funding.review.toString())
        val unknown = parseFunding("""{"view":{"review":{},"access":null,"default_initiation":"robot","default_retention":"cloud"}}""")
        assertNull(unknown.access)
        assertEquals(Initiation.Hub to Retention.GuestOnly, unknown.defaultInitiation to unknown.defaultRetention)
    }

    @Test fun everyTurnStateParses() {
        fun turn(status: String) = parseTurn("""{"view":{"turn":{"host":"h","id":"c","session":"s"},"started_ms":1,"status":$status,"events":[],"next":2,"revision":3,"asks":[]}}""").status
        assertEquals(TurnStatus.Running, turn("""{"state":"running"}"""))
        for (end in TurnEnd.entries.filter { it != TurnEnd.Unknown }) {
            assertEquals(TurnStatus.Ended(end), turn("""{"state":"ended","end":{"type":"${end.wire}"},"failure":null}"""))
        }
        assertEquals(
            TurnStatus.Ended(TurnEnd.Failed, "no", "refused", "denied"),
            turn("""{"state":"ended","end":{"type":"failed","message":"no"},"failure":{"kind":"refused","reason":"denied"}}"""),
        )
        assertEquals(TurnStatus.Ended(TurnEnd.Unknown), turn("""{"state":"ended","end":{"type":"paused"},"failure":null}"""))
        assertEquals(TurnStatus.Refused("busy"), turn("""{"state":"refused","reason":"busy"}"""))
        assertEquals(TurnStatus.FundingChanged, turn("""{"state":"funding_changed"}"""))
        assertEquals(TurnStatus.Interrupted, turn("""{"state":"interrupted"}"""))
        assertEquals(TurnStatus.Unknown, turn("""{"state":"queued"}"""))
    }

    @Test fun eventsAndAsksParseAndUnknownEventsAreSkipped() {
        val ask = """{"id":"a","tool":"shell","scopes":["ls"],"input":"ls -l","cut":true}"""
        val view = parseTurn(
            """{"view":{"turn":{"host":"h","id":"c","session":"s"},"started_ms":8,"status":{"state":"running"},"next":9,"revision":3,"asks":[$ask],"events":[
            {"type":"text","text":"hi"},{"type":"tool_started","id":"t","name":"shell"},{"type":"tool_finished","id":"t","name":"shell","failed":true},
            {"type":"asked","ask":$ask},{"type":"settled","id":"a"},{"type":"compacting"},{"type":"truncated"},{"type":"image","url":"x"}]}}""",
        )
        assertEquals(
            listOf(
                TurnEvent.Said("hi"), TurnEvent.ToolStarted("t", "shell"), TurnEvent.ToolFinished("t", "shell", true),
                TurnEvent.Compacting, TurnEvent.Truncated,
            ),
            view.events,
        )
        assertEquals(9L, view.next)
        assertEquals(8L, view.started)
        assertEquals(listOf(Ask("a", "shell", listOf("ls"), "ls -l", true)), view.asks)
    }

    @Test fun sessionTimesStayInSeconds() {
        val list = parseSessions(
            """{"view":{"state":"list","answering":["s"],"sessions":[{"enrollment":1,"session":"s","title":"","model":"m",
            "created_at":1700000000,"updated_at":1700000060,"turns":2,"incomplete":true}]}}""",
        )
        assertEquals(listOf(SessionEntry(1, "s", "", "m", 1_700_000_060, 2, true)), list.sessions)
        assertEquals(listOf("s"), list.answering)
    }

    @Test fun transcriptContentParsesAndUnknownContentStaysAHole() {
        fun item(id: String, content: String, supersedes: String = "null") = """{"id":"$id","supersedes":$supersedes,"subagent":null,"partial":false,"content":$content}"""
        val page = parseTranscript(
            """{"view":{"state":"transcript","title":"t","model":"m","created_at":1,"updated_at":2,"incomplete":true,"revision":5,"next":6,"items":[
            ${item("1", """{"user":{"text":"q"}}""")},${item("2", """{"assistant":{"text":"a","summary":true}}""", "\"1\"")},${item("3", """{"reasoning":{"text":"r"}}""")},
            ${item("4", """{"tool_call":{"call_id":"c","name":"shell"}}""")},${item("5", """{"tool_result":{"call_id":"c","text":"o","is_error":true}}""")},${item("6", """{"video":{}}""")}]}}""",
        )
        assertEquals(
            listOf(
                Content.User("q"), Content.Assistant("a", true), Content.Reasoning("r"), Content.ToolCall("c", "shell"),
                Content.ToolResult("c", "o", true), Content.Unknown,
            ),
            page.items.map { it.content },
        )
        assertEquals("1", page.items[1].supersedes)
        assertNull(page.items[0].supersedes)
        assertEquals(6L, page.next)
    }

    @Test fun refusalsTellMissingRoutesFromRefusedCalls() {
        val bare = refusalOf(ServerError(404, ""))
        assertTrue(bare.missingRoute && bare.notFound)
        val said = refusalOf(ServerError(404, """{"error":"no such computer","reason":"missing"}"""))
        assertFalse(said.missingRoute)
        assertEquals("No such computer", said.text)
        val changed = refusalOf(ServerError(409, """{"error":"the computer changed","reason":"changed"}"""))
        assertEquals("The computer changed. This page now shows the latest state.", changed.text)
        assertTrue(changed.answered)
        assertFalse(refusalOf(ServerError(502, "bad gateway")).answered)
    }
}
