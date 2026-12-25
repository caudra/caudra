package ai.caudra.android.spaces

import java.io.File
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

private val fixtures = File("../../caudra-serve/web/client/src/spaces/fixtures")

class SpacesTest {
    private val tree = parseSpaces(File(fixtures, "spaces.json").readText())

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
}
