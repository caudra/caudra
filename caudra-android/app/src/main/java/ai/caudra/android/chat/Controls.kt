package ai.caudra.android.chat

import org.json.JSONObject

internal const val SET_CONFIG_OPTION = "session/set_config_option"
internal const val CONFIG_OPTION_UPDATE = "config_option_update"
internal const val CURRENT_MODE_UPDATE = "current_mode_update"
internal const val MODEL_OPTION = "model"
internal const val EFFORT_OPTION = "effort"
internal const val MODE_OPTION = "mode"
internal const val PERMISSIONS_OPTION = "permissions"
private const val SELECT_TYPE = "select"
private const val CONFIG_OPTIONS = "configOptions"
private const val SESSION_UPDATE_KIND = "sessionUpdate"
private const val CURRENT_MODE_ID = "currentModeId"
private const val META = "_meta"
private const val CAUDRA_META = "caudra"
private const val OMITTED = "omitted"
private const val IN_FORCE = "inForce"
private const val MODES = "modes"
private const val SEPARATOR = " · "
private const val PERMISSIONS_PREFIX = "Permissions: "
private const val ELEVATED_SUFFIX = " (elevated)"
private const val UNKNOWN_PERMISSIONS = "unknown"
internal const val ASK_PERMISSIONS = "ask"
internal const val NODE_DEFAULT = ""
private const val SEARCH_FROM = 9
private val PICKER_ORDER = listOf(MODEL_OPTION, EFFORT_OPTION, MODE_OPTION, PERMISSIONS_OPTION)

internal data class ControlChoice(val value: String, val name: String, val description: String?, val short: String = name)

internal data class ControlGroup(val name: String?, val choices: List<ControlChoice>, val omitted: Int?)

internal data class ControlOption(
    val id: String,
    val name: String,
    val description: String?,
    val current: String,
    val groups: List<ControlGroup>,
    val omitted: Int?,
) {
    val choices: List<ControlChoice> get() = groups.flatMap { it.choices }
    val searchable: Boolean get() = choices.size >= SEARCH_FROM
    val currentName: String get() = choice(current)?.name ?: current

    fun choice(value: String): ControlChoice? = groups.firstNotNullOfOrNull { group -> group.choices.find { it.value == value } }

    fun matching(query: String): List<ControlGroup> {
        val needle = query.trim()
        if (needle.isEmpty()) return groups
        return groups.mapNotNull { group ->
            val groupMatches = group.name?.contains(needle, ignoreCase = true) == true
            val kept = if (groupMatches) group.choices
            else group.choices.filter { it.name.contains(needle, ignoreCase = true) || it.value.contains(needle, ignoreCase = true) }
            if (kept.isEmpty()) null else group.copy(choices = kept, omitted = null)
        }
    }
}

internal data class PendingMode(val selected: String, val inForce: String) {
    val text: String get() = "$selected selected, $inForce in force until the work ends"
}

internal data class ChatControls(val options: List<ControlOption>, val omitted: Int?, val inForce: String?) {
    private val permissions: ControlOption? get() = option(PERMISSIONS_OPTION)

    val elevated: Boolean get() = permissions?.let { elevates(it.id, it.current) } ?: true

    val permissionsName: String get() = permissions?.currentName ?: UNKNOWN_PERMISSIONS

    val pendingMode: PendingMode?
        get() {
            val mode = option(MODE_OPTION) ?: return null
            val held = inForce ?: return null
            if (held == mode.current) return null
            return PendingMode(mode.currentName, mode.choice(held)?.name ?: held)
        }

    val summary: String
        get() {
            val mode = option(MODE_OPTION)?.let { pendingMode?.text ?: it.currentName }
            val access = PERMISSIONS_PREFIX + permissionsName + if (elevated) ELEVATED_SUFFIX else ""
            return listOfNotNull(mode, access).joinToString(SEPARATOR)
        }

    val startSummary: String
        get() {
            val access = if (elevated) permissionsName + ELEVATED_SUFFIX else PERMISSIONS_PREFIX + permissionsName
            val picks = listOf(MODEL_OPTION, EFFORT_OPTION).mapNotNull { id ->
                option(id)?.let { it.choice(it.current)?.short }?.takeIf(String::isNotEmpty)
            }
            return (if (elevated) listOf(access) + picks else picks + access).joinToString(SEPARATOR)
        }

    fun option(id: String): ControlOption? = options.find { it.id == id }

    fun elevates(configId: String, value: String): Boolean = configId == PERMISSIONS_OPTION && value != ASK_PERMISSIONS && value != NODE_DEFAULT

    fun params(sessionId: String, configId: String, value: String): JSONObject? {
        option(configId)?.choice(value) ?: return null
        return JSONObject().put("sessionId", sessionId).put("configId", configId).put("value", value)
    }

    fun updated(update: JSONObject): ChatControls? {
        if (update.text(SESSION_UPDATE_KIND) != CURRENT_MODE_UPDATE) return parse(update)?.copy(inForce = inForce)
        val mode = update.text(CURRENT_MODE_ID) ?: return null
        return copy(
            options = options.map { if (it.id == MODE_OPTION) it.copy(current = mode) else it },
            inForce = inForceOf(update),
        )
    }

    companion object {
        fun parse(response: JSONObject): ChatControls? {
            val listed = response.optJSONArray(CONFIG_OPTIONS) ?: return null
            val parsed = (0 until listed.length()).mapNotNull { listed.optJSONObject(it)?.let(::parseOption) }
            val options = PICKER_ORDER.mapNotNull { id -> parsed.find { it.id == id } }
            return ChatControls(options, omittedOf(response), response.optJSONObject(MODES)?.let(::inForceOf) ?: inForceOf(response))
        }
    }
}

private fun caudraMeta(owner: JSONObject): JSONObject? = owner.optJSONObject(META)?.optJSONObject(CAUDRA_META)

private fun omittedOf(owner: JSONObject): Int? {
    val count = caudraMeta(owner)?.opt(OMITTED) as? Number ?: return null
    val whole = count.toLong()
    return if (whole.toDouble() == count.toDouble() && whole in 1L..Int.MAX_VALUE.toLong()) whole.toInt() else null
}

private fun inForceOf(owner: JSONObject): String? = caudraMeta(owner)?.text(IN_FORCE)

private fun parseChoice(entry: JSONObject): ControlChoice? {
    val value = entry.text("value") ?: return null
    return ControlChoice(value, entry.text("name") ?: value, entry.text("description")?.takeIf { it.isNotBlank() })
}

private fun parseOption(json: JSONObject): ControlOption? {
    if (json.text("type") != SELECT_TYPE) return null
    val id = json.text("id") ?: return null
    val current = json.text("currentValue")?.takeIf(String::isNotEmpty) ?: return null
    if (json.optJSONArray("options") == null) return null
    val seen = HashSet<String>()
    val groups = ArrayList<ControlGroup>()
    for (entry in json.objects("options")) {
        val group = entry.text("group")
        if (group != null) {
            val choices = entry.objects("options").mapNotNull(::parseChoice).filter { seen.add(it.value) }
            val omitted = omittedOf(entry)
            if (choices.isNotEmpty() || omitted != null) groups += ControlGroup(entry.text("name") ?: group, choices, omitted)
            continue
        }
        val choice = parseChoice(entry)?.takeIf { seen.add(it.value) } ?: continue
        val last = groups.lastOrNull()
        if (last != null && last.name == null) groups[groups.lastIndex] = last.copy(choices = last.choices + choice)
        else groups += ControlGroup(null, listOf(choice), null)
    }
    return ControlOption(id, json.text("name") ?: id, json.text("description")?.takeIf { it.isNotBlank() }, current, groups, omittedOf(json))
}
