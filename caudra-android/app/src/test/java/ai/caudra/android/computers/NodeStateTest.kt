package ai.caudra.android.computers

import ai.caudra.android.review.Tone
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private val old = Digest(listOf(1))
private val new = Digest(listOf(2))

class NodeStateTest {
    private fun builds(vararg archives: Digest, protocol: Int = 1) = NodeBuilds("1", protocol, archives.toList(), "https://x", Download.Idle)

    @Test fun aRegisteredNodeWaitsForTheComputerOrForCaudraInIt() {
        assertEquals("Computer stopped", nodeStateText(NodePhase.Registered, up = false).label)
        assertEquals("Not connected", nodeStateText(NodePhase.Disconnected, up = true).label)
        assertFalse(nodeStateText(NodePhase.Disconnected, up = true, disposable = true).detail!!.contains("restart"))
        assertNull(nodeStateText(NodePhase.Disconnected, up = true, unreached = true).detail)
        assertEquals(NodeText("Connected", PillTone.Ok), nodeStateText(NodePhase.Connected, up = true))
    }

    @Test fun aBuildIsReadyOnlyWhenTheHubSpeaksTheSameProtocol() {
        assertEquals(new, readyBuild(builds(new, old), null))
        assertEquals(new, readyBuild(builds(new), builds()))
        assertNull(readyBuild(builds(new), builds(new, protocol = 2)))
        assertNull(readyBuild(builds(), builds()))
    }

    @Test fun aBuildIsOutdatedOnceItsMachineHasANewerOne() {
        val status = NodeStatus(NodePhase.Connected, "hub", archive = old)
        assertTrue(nodeOutdated(status, builds(new)))
        assertTrue(nodeOutdated(status, builds(new, old)))
        assertFalse(nodeOutdated(status, builds(old, new)))
        assertFalse(nodeOutdated(status, builds()))
        assertFalse(nodeOutdated(status, null))
        assertFalse(nodeOutdated(status.copy(archive = null), builds(new)))
    }

    @Test fun everyEndTellsItsReason() {
        fun ended(end: TurnEnd, message: String? = null, failure: String? = null, reason: String? = null) = turnEndText(TurnStatus.Ended(end, message, failure, reason))
        assertNull(turnEndText(TurnStatus.Running))
        assertNull(ended(TurnEnd.Finished))
        assertEquals(EndText("Stopped.", Tone.Info), ended(TurnEnd.Cancelled))
        assertEquals("The model provider didn't accept the account's key.", ended(TurnEnd.Failed, "x", "rejected", "provider_auth")?.text)
        assertEquals("The model provider refused the request.", ended(TurnEnd.Failed, "x", "rejected", "new")?.text)
        assertEquals("what the hub said", ended(TurnEnd.Failed, "what the hub said", "new")?.text)
        assertEquals("Another turn is running in this session.", turnEndText(TurnStatus.Refused("busy"))?.text)
        assertEquals(
            "The computer no longer offers an MCP server you picked, so your prompt did not run. Change MCP servers, or start again if the session is new.", turnEndText(TurnStatus.Refused("servers"))?.text,
        )
        assertEquals("The computer refused the turn.", turnEndText(TurnStatus.Refused("new"))?.text)
        assertEquals(Tone.Warning, turnEndText(TurnStatus.FundingChanged)?.tone)
        assertEquals("The computer went away. What it saved shows here once it is back.", turnEndText(TurnStatus.Interrupted)?.text)
        assertTrue(turnEndText(TurnStatus.Unknown) != null && ended(TurnEnd.Unknown) != null)
    }

    @Test fun progressSaysHowMuchHowFastAndHowLong() {
        val mb = 1024L * 1024
        assertEquals("1.5 MB of 3 MB · 512 kB/s · about 5 s left", progressText(Progress(mb * 3 / 2, mb * 3, 512.0 * 1024, 4.6 + 1)))
        assertEquals("12 bytes · waiting…", progressText(Progress(12, null, 0.0, 9.0)))
        assertEquals("", progressText(Progress(0, null, null, null)))
        assertEquals(0.5f, fraction(Progress(1, 2, null, null)))
        assertNull(fraction(Progress(1, null, null, null)))
    }

    @Test fun timeLeftIsRoundedAsPeopleSayIt() {
        assertEquals(
            listOf("less than 5 s", "about 40 s", "about 1 min", "about 3 min", "about 1 h", "about 1 h 10 min"),
            listOf(4.0, 41.0, 59.0, 170.0, 3590.0, 4200.0).map(::timeLeftText),
        )
    }

    @Test fun moneyAndAccessReadInOneLine() {
        val quota = Quota(Amounts(1, 2_000_000), 1, 1)
        val model = ModelSelection(ModelKey("opus", "work"), 1)
        val access = ModelAccess(Initiation.Hub, Retention.Hub, listOf(model), Quota(Amounts(1, 10_005_000), 1, 1), quota)
        assertEquals("opus · up to $2.00 a turn and $10.01 a day", accessSummary(access))
        assertEquals("2 models · up to $2.00 a turn and $10.01 a day", accessSummary(access.copy(models = listOf(model, model))))
        assertEquals("caudra node --forward-computer hub:c1", forwardCommand("hub", "c1"))
    }
}
