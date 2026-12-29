package ai.caudra.android.spaces

import java.io.File
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

internal val spaceFixtures = File("../../caudra-serve/web/client/src/spaces/fixtures")

class SpacesTest {
    private val tree = parseSpaces(File(spaceFixtures, "spaces.json").readText())

    @Test fun rowsSayWhatTheySpentAndWhoPausesThem() {
        val (all, general, caudra, release) = tree.spaces
        assertEquals(listOf("$1.50 this month", "$0.00 this month", "$1.50 of $50 today", "$1.50 this month"), tree.spaces.map(::spendText))
        assertEquals("29,876 tokens this month", spendText(release.copy(spent = Spent(0.0, 29_876, Period.MONTH))))
        fun spent(budget: String) = spendText(release.copy(limits = JSONObject("""{"budget":$budget}"""), spent = Spent(1012.3, 1_830_000, Period.WEEK)))
        assertEquals("$1,012.30 of $2,000 this week", spent("""{"usd":2000.0,"per":"week"}"""))
        assertEquals("1,830,000 of 5,000,000 tokens this week", spent("""{"tokens":5000000,"per":"week"}"""))
        assertEquals("$1,012.30 of $1,100.50, 1,830,000 of 5,000,000 tokens this week", spent("""{"usd":1100.5,"tokens":5000000,"per":"week"}"""))

        assertEquals(listOf(null, null, null, "Paused"), tree.spaces.map { pauseText(tree, it) })
        val held = tree.copy(spaces = listOf(all.copy(paused = true), general, caudra.copy(paused = true), release.copy(paused = false)))
        assertEquals(listOf("Paused", "Paused by All spaces", "Paused", "Paused by Caudra"), held.spaces.map { pauseText(held, it) })
    }

    @Test fun onlyASpaceThatWorksCanBePaused() {
        val (all, general, caudra, release) = tree.spaces
        assertEquals(listOf(general, caudra), tree.spaces.filter(tree::canPause))
        val held = tree.copy(spaces = listOf(all, general, caudra.copy(paused = true), release.copy(paused = false)))
        assertEquals(listOf(general), held.spaces.filter(held::canPause))
    }

    private fun limited(limits: String, usd: Double = 12.3, tokens: Long = 1_830_000) =
        tree.spaces.last().copy(limits = JSONObject(limits), spent = Spent(usd, tokens, Period.WEEK))

    @Test fun aRaiseKeepsTheOtherLimits() {
        val space = limited("""{"tools":{"except":["browser"]},"later":7,"budget":{"usd":20.0,"tokens":5000000,"per":"week"}}""")
        val limits = raisedLimits(space, Budget(40.0, 5_000_000))!!
        assertEquals(setOf("tools", "later", "budget"), limits.keys().asSequence().toSet())
        assertEquals("""{"except":["browser"]}""", limits.getJSONObject("tools").toString())
        assertEquals(7, limits.getInt("later"))
        fun amounts(limits: JSONObject) = limits.getJSONObject("budget").run { keys().asSequence().associateWith(::get) }
        assertEquals(mapOf("usd" to 40.0, "tokens" to 5_000_000L, "per" to "week"), amounts(limits))
        assertEquals(20.0, space.limits.getJSONObject("budget").getDouble("usd"), 0.0)

        val inDollars = limited("""{"budget":{"usd":7.5,"per":"week"}}""", usd = 7.6)
        assertEquals("7.5", plainDollars(inDollars.budget!!.usd!!))
        assertEquals(mapOf("usd" to 20.0, "per" to "week"), amounts(raisedLimits(inDollars, Budget(20.0, null))!!))
        assertNull(raisedLimits(inDollars, Budget(20.0, 5_000_000)))
        assertNull(raisedLimits(limited("{}"), Budget(null, null)))
    }

    @Test fun aRaiseNeedsMoreThanSpent() {
        val budget = """{"budget":{"usd":20.0,"tokens":5000000,"per":"week"}}"""
        fun Space.takes(usd: String, tokens: String) = raisedLimits(this, Budget(dollarsIn(usd), tokensIn(tokens))) != null
        val working = limited(budget)
        assertFalse(working.takes("20", "5,000,000"))
        assertTrue(working.takes("40", "5,000,000"))
        assertTrue(working.takes("20", "6 000 000"))
        assertFalse(working.takes("15", "6,000,000"))
        assertFalse(working.takes("40", "4,000,000"))
        for (written in listOf("", "a lot", "20,50", "NaN")) assertFalse(working.takes(written, "6,000,000"))
        for (written in listOf("", "9.000.000", "0x989680")) assertFalse(working.takes("40", written))

        val spent = limited(budget, usd = 25.0, tokens = 5_000_000)
        assertFalse(spent.takes("25", "6,000,000"))
        assertTrue(spent.takes("25.01", "6,000,000"))
        assertFalse(spent.takes("40", "5,000,000"))
    }

    @Test fun aTypedAmountGoesOnceTheBudgetOrItsPeriodChanges() {
        val budget = """{"budget":{"usd":20.0,"tokens":5000000,"per":"week"}}"""
        val space = limited(budget)
        fun keeps(now: Space) = typedFor(now) == typedFor(space)
        assertTrue(keeps(limited("""{"effort":"low",""" + budget.drop(1), usd = 13.0, tokens = 1_900_000).copy(name = "Canary", paused = false)))
        assertFalse(keeps(space.copy(spent = space.spent.copy(per = Period.DAY))))
        for ((now, new) in listOf("20.0" to "10.0", "5000000" to "6000000", ""","tokens":5000000""" to ""))
            assertFalse(keeps(limited(budget.replace(now, new))))
    }

    @Test fun anAmountThatIsTooLowSaysWhy() {
        val budget = """{"budget":{"usd":20.0,"tokens":5000000,"per":"week"}}"""
        fun Space.problems(usd: String, tokens: String) = listOf(dollarsProblem(this, dollarsIn(usd)), tokensProblem(this, tokensIn(tokens)))
        val fine = listOf(null, null)
        val working = limited(budget)
        assertEquals(fine, working.problems("20", "5,000,000"))
        assertEquals(fine, working.problems("20.01", "5,000,001"))
        assertEquals(List(2) { "This is less than the budget now." }, working.problems("12", "4,999,999"))
        assertEquals(listOf("Write the dollars as a number, such as 20 or 7.50.", "Write the tokens as a whole number, such as 5,000,000."), working.problems("", "a lot"))

        val spent = limited(budget, usd = 20.3, tokens = 5_200_000)
        assertEquals(fine, spent.problems("20", "5,000,000"))
        assertEquals(fine, spent.problems("20.31", "5,200,001"))
        assertEquals(listOf("Write more than the $20.30 that were spent.", "Write more than the 5,200,000 tokens that were spent."), spent.problems("20.30", "1"))
    }

    private val forEverySession = "This changes the limits for every session in this space and its inner spaces."

    @Test fun allowNamesTheEntriesThatGo() {
        val release = tree.spaces.last()
        val open = SpaceBlock(release.id, "browser:open", "{}")
        assertEquals(listOf(forEverySession), allowLines(release, open, listOf("browser:open")))
        assertEquals(listOf(forEverySession, "Removes the entry browser:*.", "Removes the entry browser."), allowLines(release, open, listOf("browser:*", "browser:open", "browser")))
        assertEquals("Release allows browser:open now. Ask the agent to try again.", allowedText(release, open, Written(7, 7, listOf("browser:*"))))
        assertEquals("Release allows this already.", allowedText(release, open, Written(7, null, emptyList())))
    }

    @Test fun readOnlyCommandsAreAllowedWithoutTheRestOfTheShell() {
        val refusal = JSONObject("""{"refusal":"blocked","part":"tool","item":"shell","by":{"space":{"id":"spc_a"}}}""")
        val wholeShell = JSONObject().put("part", "tool").put("item", "shell").toString()
        assertEquals(listOf(wholeShell), spaceBlock(refusal)!!.offers.map { it.body })
        val offers = spaceBlock(refusal.put("reads", true))!!.offers
        assertEquals(listOf("""{"read_only_commands":true}""", wholeShell), offers.map { it.body })
        val (readOnly, shell) = offers
        assertEquals("Release allows read-only commands now. Ask the agent to try again.", allowedText(tree.spaces.last(), readOnly, Written(7, 7, listOf("shell"))))

        fun lines(block: SpaceBlock, writes: Boolean?): List<String> {
            val hub = JSONObject(File(spaceFixtures, "spaces.json").readText())
            hub.getJSONArray("spaces").getJSONObject(0).put("writes", writes)
            return allowLines(parseSpaces(hub.toString()).spaces.first(), block, listOf("shell"))
        }
        assertEquals(listOf(forEverySession, "Removes the entry shell."), lines(readOnly, writes = null))
        assertEquals(listOf(forEverySession, "Removes the entry shell.", "Caudra checks each command before it runs, but does not sandbox it. " +
            "Agents here can also change files on this machine, so they can still get around this limit."), lines(readOnly, writes = true))
        assertEquals(listOf(forEverySession, "An agent with shell on this machine runs as you and can get around a space."), lines(shell, writes = true))
    }
}
