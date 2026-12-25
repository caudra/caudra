package ai.caudra.android.spaces

import java.io.File
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

internal val spaceFixtures = File("../../caudra-serve/web/client/src/spaces/fixtures")

class SpacesTest {
    private val tree = parseSpaces(File(spaceFixtures, "spaces.json").readText())

    @Test fun rowsSayWhatTheySpentAndWhoPausesThem() {
        val (all, general, caudra, release) = tree.spaces
        assertEquals(listOf("$1.50 this month", "$0.00 this month", "$1.50 of $50 today", "$1.50 this month"), tree.spaces.map(::spendText))
        fun spent(budget: String) = spendText(release.copy(limits = JSONObject("""{"budget":$budget}"""), spent = Spent(1012.3, 1_830_000, Period.WEEK)))
        assertEquals("$1,012.30 of $2,000 this week", spent("""{"usd":2000.0,"per":"week"}"""))
        assertEquals("1,830,000 of 5,000,000 tokens this week", spent("""{"tokens":5000000,"per":"week"}"""))
        assertEquals("$1,012.30 of $1,100.50, 1,830,000 of 5,000,000 tokens this week", spent("""{"usd":1100.5,"tokens":5000000,"per":"week"}"""))

        assertEquals(listOf(null, null, null, "Paused"), tree.spaces.map { pauseText(tree, it) })
        val held = tree.copy(spaces = listOf(all.copy(paused = true), general, caudra.copy(paused = true), release.copy(paused = false)))
        assertEquals(listOf("Paused", "Paused by All spaces", "Paused", "Paused by Caudra"), held.spaces.map { pauseText(held, it) })
    }

    @Test fun allowNamesTheEntriesThatGo() {
        val release = tree.spaces.last()
        val limits = "This changes the limits for every session in this space and its inner spaces."
        val open = SpaceBlock(release.id, "browser:open", "{}")
        assertEquals(listOf(limits), allowLines(open, listOf("browser:open")))
        assertEquals(listOf(limits, "Removes the entry browser:*.", "Removes the entry browser."), allowLines(open, listOf("browser:*", "browser:open", "browser")))
        assertEquals(listOf(limits, "An agent with shell on this machine runs as you and can get around a space."),
            allowLines(SpaceBlock(release.id, "shell", "{}", shell = true), listOf("shell")))
        assertEquals("Release allows browser:open now. Ask the agent to try again.", allowedText(release, open, Written(7, 7, listOf("browser:*"))))
        assertEquals("Release allows this already.", allowedText(release, open, Written(7, null, emptyList())))
    }
}
