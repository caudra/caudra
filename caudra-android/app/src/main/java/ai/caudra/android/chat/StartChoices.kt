package ai.caudra.android.chat

import ai.caudra.android.network.Server
import android.content.Context
import android.content.SharedPreferences
import androidx.core.content.edit
import org.json.JSONObject

internal const val MODELS_CHANGED = "_caudra/models/changed"
internal const val START_MODEL_FEATURE = "session/new/model"
private const val PRIVATE_PERMISSIONS = "incognito-permissions"
private const val NODE_DEFAULT_NAME = "Default"
private const val LAST = "last"
private const val LAST_SESSION = "session"

internal data class CatalogModel(val id: String, val name: String, val provider: String, val efforts: List<String>, val defaultEffort: String?)

internal data class ModelCatalog(val models: List<CatalogModel>, val default: CatalogModel) {
    fun find(id: String?) = models.find { it.id == id }

    companion object {
        fun parse(catalog: JSONObject?): ModelCatalog? {
            val models = catalog?.objects("models").orEmpty().mapNotNull { row ->
                val id = row.text("id") ?: return@mapNotNull null
                CatalogModel(id, row.text("name") ?: id, row.text("providerName") ?: row.text("provider").orEmpty(),
                    row.strings("efforts"), row.text("defaultEffort"))
            }.distinctBy { it.id }
            val default = models.find { it.id == catalog?.text("defaultModel") } ?: return null
            return ModelCatalog(models, default)
        }
    }
}

internal class StartChoices(
    private val read: (String) -> String?, private val write: (String, String?) -> Unit,
    /** Goes back to the usual choices, for when a session [like] the last one cannot start in its project. */
    val forgetLast: () -> Unit = {},
) {
    private constructor(store: SharedPreferences) : this({ store.getString(it, null) }, { key, value -> store.edit { putString(key, value) } })
    constructor(context: Context, server: Server) : this(store(context, server))

    fun controls(node: String, models: ModelCatalog?): ChatControls =
        controls(node, models, permissions("When a tool call needs approval. Deny rules apply in every mode.", read("$node/$PERMISSIONS_OPTION"), listOf(
            ControlChoice(NODE_DEFAULT, NODE_DEFAULT_NAME, "Use this node’s permission setting"),
            ASK_CHOICE,
            ControlChoice("auto", "Auto", "The decision engine screens calls before asking"),
            YOLO_CHOICE,
        )))

    fun privateControls(node: String, models: ModelCatalog?, access: PrivateAccess): ChatControls {
        val permissions = permissions("When a tool call needs approval. Incognito chats only read.", read("$node/$PRIVATE_PERMISSIONS"),
            listOfNotNull(ASK_CHOICE, YOLO_CHOICE.takeIf { access.yolo == true }))
        return controls(node, models, permissions, efforts = access.yolo != null)
    }

    fun choose(node: String, models: ModelCatalog?, option: String, value: String, incognito: Boolean = false) {
        val key = when {
            option == EFFORT_OPTION -> effortKey(node, models?.let { it.find(read("$node/$MODEL_OPTION")) ?: it.default } ?: return)
            option == PERMISSIONS_OPTION && incognito -> "$node/$PRIVATE_PERMISSIONS"
            else -> "$node/$option"
        }
        write(key, value.ifEmpty { null })
    }

    /** Keeps what [session] runs with, for a new session [like] it. */
    fun used(node: String, session: String, controls: ChatControls) {
        val model = controls.option(MODEL_OPTION)?.current ?: return
        val last = JSONObject().put(LAST_SESSION, session).put("$node/$MODEL_OPTION", model)
            .putOpt("$node/$EFFORT_OPTION/$model", controls.option(EFFORT_OPTION)?.current)
            .putOpt("$node/$PERMISSIONS_OPTION", controls.option(PERMISSIONS_OPTION)?.current)
        write(LAST, last.toString())
    }

    /** These choices, but starting from what [session] ran with if it is the last one [used]. */
    fun like(session: String?): StartChoices {
        var last = read(LAST)?.let(::JSONObject)?.takeIf { session != null && it.text(LAST_SESSION) == session }
        if (last == null) return this
        return StartChoices({ last?.text(it) ?: read(it) }, { key, value ->
            write(key, value)
            last?.let { write(LAST, it.put(key, value).toString()) }
        }) {
            last = null
            write(LAST, null)
        }
    }

    private fun controls(node: String, models: ModelCatalog?, permissions: ControlOption, efforts: Boolean = true): ChatControls {
        val wanted = read("$node/$MODEL_OPTION")
        val chosen = models?.find(wanted)
        val model = chosen ?: models?.default
        val options = listOfNotNull(
            models?.option(chosen, missing = wanted.takeIf { chosen == null }),
            model?.takeIf { efforts && it.efforts.isNotEmpty() }?.let { it.effort(read(effortKey(node, it))) },
            permissions,
        )
        return ChatControls(options, null, null)
    }

    private fun effortKey(node: String, model: CatalogModel) = "$node/$EFFORT_OPTION/${model.id}"

    companion object {
        private fun store(context: Context, server: Server) = context.getSharedPreferences("start-choices.${server.id}", Context.MODE_PRIVATE)

        fun forget(context: Context, server: Server) = store(context, server).edit(commit = true) { clear() }
    }
}

private val ASK_CHOICE = ControlChoice(ASK_PERMISSIONS, "Ask", "Ask before each call that needs approval")
private val YOLO_CHOICE = ControlChoice("yolo", "YOLO", "Run every call without asking")

private fun permissions(description: String, wanted: String?, choices: List<ControlChoice>) =
    ControlOption(PERMISSIONS_OPTION, "Permissions", description, (choices.find { it.value == wanted } ?: choices.first()).value,
        listOf(ControlGroup(null, choices, null)), null)

private fun ModelCatalog.option(chosen: CatalogModel?, missing: String?): ControlOption {
    val follow = ControlChoice(NODE_DEFAULT, "$NODE_DEFAULT_NAME (${default.name})", null, default.name)
    val groups = models.groupBy { it.provider }.map { (provider, models) ->
        ControlGroup(provider.ifBlank { null }, models.map { ControlChoice(it.id, it.name, null) }, null)
    }
    return ControlOption(MODEL_OPTION, "Model", missing?.let { "$it isn’t available on this node now. New chats use the default." },
        chosen?.id ?: NODE_DEFAULT, listOf(ControlGroup(null, listOf(follow), null)) + groups, null)
}

private fun CatalogModel.effort(wanted: String?): ControlOption {
    val follow = ControlChoice(NODE_DEFAULT, defaultEffort?.let { "$NODE_DEFAULT_NAME ($it)" } ?: NODE_DEFAULT_NAME, null, defaultEffort.orEmpty())
    return ControlOption(EFFORT_OPTION, "Effort", null, wanted?.takeIf { it in efforts } ?: NODE_DEFAULT,
        listOf(ControlGroup(null, listOf(follow) + efforts.map { ControlChoice(it, it, null) }, null)), null)
}
