package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val HOME = "self"
private const val LAPTOP = "laptop"

internal fun memoryChoices(stored: MutableMap<String, String?> = mutableMapOf()) = StartChoices(stored::get, stored::set)

class StartChoicesTest {
    private val choices = memoryChoices()
    private val catalog = catalog("a/one", "b/two")

    private fun catalog(vararg ids: String) = ModelCatalog.parse(JSONObject().put("defaultModel", ids.first()).put("models", JSONArray(ids.map {
        JSONObject().put("id", it).put("name", it.substringAfter('/')).put("providerName", it.substringBefore('/'))
            .put("efforts", JSONArray(listOf("low", "high"))).put("defaultEffort", "low")
    })))!!

    private fun current(option: String, node: String = HOME, models: ModelCatalog? = catalog) = choices.controls(node, models).option(option)?.current

    @Test fun aCatalogWithoutItsDefaultOffersNoModels() {
        for (json in listOf("{}", """{"models":[{"id":"a"}]}""", """{"defaultModel":"b","models":[{"id":"a"}]}""", """{"defaultModel":"a","models":[{"name":"a"}]}""")) {
            assertNull(json, ModelCatalog.parse(JSONObject(json)))
        }
        assertEquals(CatalogModel("a", "a", "", emptyList(), null), ModelCatalog.parse(JSONObject("""{"defaultModel":"a","models":[{"id":"a"},{"id":"a"}]}"""))?.models?.single())
        assertEquals(listOf(PERMISSIONS_OPTION), choices.controls(HOME, null).options.map { it.id })
    }

    @Test fun nothingChosenFollowsTheNode() {
        val controls = choices.controls(HOME, catalog)
        assertTrue(controls.options.all { it.current == NODE_DEFAULT })
        assertFalse(controls.elevated)
        assertEquals("one · low · Permissions: Default", controls.startSummary)
    }

    @Test fun choicesStayWithTheirNodeAndEffortWithItsModel() {
        choices.choose(HOME, catalog, EFFORT_OPTION, "high")
        choices.choose(HOME, catalog, MODEL_OPTION, "b/two")
        choices.choose(HOME, catalog, PERMISSIONS_OPTION, "yolo")
        assertEquals(NODE_DEFAULT, current(EFFORT_OPTION))
        assertEquals("YOLO (elevated) · two · low", choices.controls(HOME, catalog).startSummary)
        choices.choose(HOME, catalog, MODEL_OPTION, NODE_DEFAULT)
        assertEquals("high", current(EFFORT_OPTION))
        assertTrue(choices.controls(LAPTOP, catalog).options.all { it.current == NODE_DEFAULT })
    }

    @Test fun aSessionLikeTheLastStartsWithWhatThatOneRan() {
        choices.choose(HOME, catalog, EFFORT_OPTION, "low")
        val ran = memoryChoices()
        ran.choose(HOME, catalog, MODEL_OPTION, "b/two")
        ran.choose(HOME, catalog, EFFORT_OPTION, "high")
        ran.choose(HOME, catalog, PERMISSIONS_OPTION, "yolo")
        choices.used(HOME, "self/1", ran.controls(HOME, catalog))

        val like = choices.like("self/1")
        assertEquals("YOLO (elevated) · two · high", like.controls(HOME, catalog).startSummary)
        assertEquals("one · low · Permissions: Default", choices.controls(HOME, catalog).startSummary)
        assertEquals("one · low · Permissions: Default", choices.like("self/2").controls(HOME, catalog).startSummary)
        assertEquals("one · low · Permissions: Default", choices.like(null).controls(HOME, catalog).startSummary)

        like.choose(HOME, catalog, PERMISSIONS_OPTION, NODE_DEFAULT)
        like.choose(HOME, catalog, MODEL_OPTION, "a/one")
        assertEquals("one · low · Permissions: Default", like.controls(HOME, catalog).startSummary)
        assertEquals("one · low · Permissions: Default", choices.like("self/1").controls(HOME, catalog).startSummary)

        choices.used(HOME, "self/1", ran.controls(HOME, catalog))
        val lost = choices.like("self/1")
        lost.forgetLast()
        assertEquals("one · low · Permissions: Default", lost.controls(HOME, catalog).startSummary)
        assertEquals("one · low · Permissions: Default", choices.like("self/1").controls(HOME, catalog).startSummary)
    }

    @Test fun aMissingModelFallsBackAndReturnsWithTheCatalog() {
        choices.choose(HOME, catalog, MODEL_OPTION, "b/two")
        val without = choices.controls(HOME, catalog("a/one")).option(MODEL_OPTION)!!
        assertEquals(NODE_DEFAULT, without.current)
        assertTrue(without.description!!.contains("b/two"))
        assertEquals("b/two", current(MODEL_OPTION))
        assertNull(choices.controls(HOME, catalog).option(MODEL_OPTION)!!.description)
    }
}
