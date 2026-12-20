package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val SESSION = "s1"
private const val CLAUDE = "anthropic/claude"
private const val SONNET = "anthropic/sonnet"
private const val GROK = "xai/grok"

private fun choice(value: String, name: String = value, description: String? = null): JSONObject =
    JSONObject().put("value", value).put("name", name).apply { description?.let { put("description", it) } }

private fun meta(vararg fields: Pair<String, Any>): JSONObject {
    val caudra = JSONObject()
    fields.forEach { (key, value) -> caudra.put(key, value) }
    return JSONObject().put("caudra", caudra)
}

private fun select(id: String, current: String, options: JSONArray, name: String = id.replaceFirstChar { it.uppercase() }): JSONObject =
    JSONObject().put("id", id).put("name", name).put("type", "select").put("currentValue", current).put("options", options)

private fun modelOption(current: String = CLAUDE): JSONObject = select(
    MODEL_OPTION,
    current,
    JSONArray()
        .put(JSONObject().put("group", "anthropic").put("name", "Anthropic")
            .put("options", JSONArray().put(choice(CLAUDE, "claude")).put(choice(SONNET, "sonnet"))))
        .put(JSONObject().put("group", "xai").put("name", "xAI").put("options", JSONArray().put(choice(GROK, "grok")))
            .put("_meta", meta("omitted" to 4))),
)

private fun modeOption(current: String = "build"): JSONObject =
    select(MODE_OPTION, current, JSONArray().put(choice("build", "Build")).put(choice("plan", "Plan")))

private fun permissionsOption(current: String = "ask"): JSONObject = select(
    PERMISSIONS_OPTION,
    current,
    JSONArray()
        .put(choice("ask", "Ask", "Ask before each call that needs approval"))
        .put(choice("auto", "Auto", "The decision engine screens calls before asking"))
        .put(choice("yolo", "YOLO", "Run every call without asking")),
).put("description", "When a tool call needs approval. Deny rules apply in every mode.")

private fun response(vararg options: JSONObject): JSONObject =
    JSONObject().put("sessionId", SESSION).put("configOptions", JSONArray().apply { options.forEach { put(it) } })

private fun controls(permissions: String = "ask", mode: String = "build"): ChatControls =
    ChatControls.parse(response(permissionsOption(permissions), modeOption(mode), modelOption()))!!

class ControlsTest {
    @Test fun optionsComeInPickerOrderWithoutUnknownOrBooleanOnes() {
        val fast = JSONObject().put("id", "fast").put("name", "Fast mode").put("type", "boolean").put("currentValue", false)
        val other = select("other", "a", JSONArray().put(choice("a")))
        val parsed = ChatControls.parse(response(permissionsOption(), fast, modeOption(), other, modelOption()))!!
        assertEquals(listOf(MODEL_OPTION, MODE_OPTION, PERMISSIONS_OPTION), parsed.options.map { it.id })
    }

    @Test fun groupedChoicesKeepTheirGroupsAndOmittedCounts() {
        val model = controls().option(MODEL_OPTION)!!
        assertEquals(listOf("Anthropic", "xAI"), model.groups.map { it.name })
        assertEquals(listOf(CLAUDE, SONNET, GROK), model.choices.map { it.value })
        assertEquals(4, model.groups[1].omitted)
        assertEquals("claude", model.currentName)
    }

    @Test fun ungroupedChoicesShareOneUnnamedGroup() {
        val permissions = controls().option(PERMISSIONS_OPTION)!!
        assertEquals(1, permissions.groups.size)
        assertNull(permissions.groups[0].name)
        assertEquals(listOf("ask", "auto", "yolo"), permissions.choices.map { it.value })
    }

    @Test fun repeatedValuesAreListedOnce() {
        val options = JSONArray().put(choice("a", "first")).put(choice("a", "second")).put(choice("b"))
        val parsed = ChatControls.parse(response(select(EFFORT_OPTION, "a", options)))!!
        assertEquals(listOf("first", "b"), parsed.option(EFFORT_OPTION)!!.choices.map { it.name })
    }

    @Test fun aResponseWithoutConfigOptionsIsNotControls() {
        assertNull(ChatControls.parse(JSONObject().put("sessionId", SESSION)))
    }

    @Test fun malformedOptionsReadAsAbsent() {
        val noCurrent = JSONObject().put("id", MODE_OPTION).put("type", "select").put("options", JSONArray())
        val noOptions = JSONObject().put("id", PERMISSIONS_OPTION).put("type", "select").put("currentValue", "ask")
        assertTrue(ChatControls.parse(response(noCurrent, noOptions))!!.options.isEmpty())
    }

    @Test fun settingsOmittedAndModeInForceComeFromMeta() {
        val loaded = response(modeOption("plan")).put("_meta", meta("omitted" to 2))
            .put("modes", JSONObject().put("_meta", meta("inForce" to "build")))
        val parsed = ChatControls.parse(loaded)!!
        assertEquals(2, parsed.omitted)
        assertEquals(PendingMode("Plan", "Build"), parsed.pendingMode)
        assertEquals("Plan selected, Build in force until the work ends · Permissions: unknown (elevated)", parsed.summary)
    }

    @Test fun nonPositiveOrFractionalOmittedCountsAreIgnored() {
        assertNull(ChatControls.parse(response().put("_meta", meta("omitted" to 0)))!!.omitted)
        assertNull(ChatControls.parse(response().put("_meta", meta("omitted" to 1.5)))!!.omitted)
    }

    @Test fun askIsNotElevated() {
        val parsed = controls()
        assertFalse(parsed.elevated)
        assertEquals("Build · Permissions: Ask", parsed.summary)
    }

    @Test fun everyPermissionButAskIsElevated() {
        for (value in listOf("auto", "yolo")) assertTrue(value, controls(permissions = value).elevated)
        assertEquals("Plan · Permissions: YOLO (elevated)", controls("yolo", "plan").summary)
    }

    @Test fun anUnlistedCurrentPermissionIsElevated() {
        val parsed = controls(permissions = "unknown")
        assertTrue(parsed.elevated)
        assertEquals("Build · Permissions: unknown (elevated)", parsed.summary)
    }

    @Test fun onlyRaisingPermissionsElevates() {
        val parsed = controls(permissions = "yolo")
        assertTrue(parsed.elevates(PERMISSIONS_OPTION, "auto"))
        assertFalse(parsed.elevates(PERMISSIONS_OPTION, "ask"))
        assertFalse(parsed.elevates(MODE_OPTION, "plan"))
        assertFalse(parsed.elevates(MODEL_OPTION, GROK))
    }

    @Test fun missingPermissionsReadAsElevated() {
        val parsed = ChatControls.parse(response(modelOption()))!!
        assertTrue(parsed.elevated)
        assertEquals("Permissions: unknown (elevated)", parsed.summary)
    }

    @Test fun onlyAskIsSafeWhateverTheOrder() {
        val reordered = select(
            PERMISSIONS_OPTION,
            "yolo",
            JSONArray().put(choice("yolo", "YOLO")).put(choice("auto", "Auto")).put(choice("ask", "Ask")),
        )
        val parsed = ChatControls.parse(response(reordered))!!
        assertTrue(parsed.elevated)
        assertTrue(parsed.elevates(PERMISSIONS_OPTION, "auto"))
        assertFalse(parsed.elevates(PERMISSIONS_OPTION, "ask"))
    }

    @Test fun paramsNameTheSessionOptionAndValue() {
        val params = controls().params(SESSION, MODEL_OPTION, GROK)!!
        assertEquals(SESSION, params.getString("sessionId"))
        assertEquals(MODEL_OPTION, params.getString("configId"))
        assertEquals(GROK, params.getString("value"))
        assertEquals(3, params.length())
    }

    @Test fun paramsRefuseUnknownOptionsAndValues() {
        val parsed = controls()
        assertNull(parsed.params(SESSION, "fast", "true"))
        assertNull(parsed.params(SESSION, PERMISSIONS_OPTION, "root"))
        assertNull(parsed.params(SESSION, MODE_OPTION, CLAUDE))
    }

    @Test fun searchMatchesChoiceNamesValuesAndGroups() {
        val model = controls().option(MODEL_OPTION)!!
        assertEquals(listOf(SONNET), model.matching("SON").flatMap { it.choices }.map { it.value })
        assertEquals(listOf(GROK), model.matching("xai").flatMap { it.choices }.map { it.value })
        assertEquals(listOf(CLAUDE, SONNET), model.matching("Anthropic").flatMap { it.choices }.map { it.value })
        assertTrue(model.matching("nothing").isEmpty())
        assertEquals(model.groups, model.matching("  "))
    }

    @Test fun manyChoicesAreSearchable() {
        val many = JSONArray().apply { repeat(9) { put(choice("m$it")) } }
        assertTrue(ChatControls.parse(response(select(MODEL_OPTION, "m0", many)))!!.option(MODEL_OPTION)!!.searchable)
        assertFalse(controls().option(PERMISSIONS_OPTION)!!.searchable)
    }

    @Test fun aConfigUpdateReplacesOptionsAndKeepsTheModeInForce() {
        val loaded = ChatControls.parse(response(modeOption("plan")).put("modes", JSONObject().put("_meta", meta("inForce" to "build"))))!!
        val update = response(modeOption("plan"), permissionsOption("yolo")).put("sessionUpdate", CONFIG_OPTION_UPDATE)
        val updated = loaded.updated(update)!!
        assertTrue(updated.elevated)
        assertEquals("build", updated.inForce)
    }

    @Test fun aModeUpdateMovesTheSelectedModeAndItsInForce() {
        val update = JSONObject().put("sessionUpdate", CURRENT_MODE_UPDATE).put("currentModeId", "plan").put("_meta", meta("inForce" to "build"))
        val updated = controls().updated(update)!!
        assertEquals("plan", updated.option(MODE_OPTION)!!.current)
        assertEquals(PendingMode("Plan", "Build"), updated.pendingMode)
        val settled = updated.updated(JSONObject().put("sessionUpdate", CURRENT_MODE_UPDATE).put("currentModeId", "plan"))!!
        assertNull(settled.pendingMode)
    }

    @Test fun anUnrelatedUpdateIsNotControls() {
        assertNull(controls().updated(JSONObject().put("sessionUpdate", "plan")))
    }
}
