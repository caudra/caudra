package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.StateFlow

internal enum class Page { Computer, Access, NewSession, Session }

/** What the person looks at. `name` is the computer's name when it was opened, for a machine that tells nothing now. */
internal data class Route(val node: String, val id: String, val name: String, val page: Page = Page.Computer, val session: String? = null) {
    /** The parts to keep through process death. Forms are dropped, as what the person typed stays in memory only. */
    fun save(): List<String> = listOf(node, id, name, session.orEmpty())

    companion object {
        fun restore(saved: List<String>): Route? {
            val (node, id, name, session) = saved.takeIf { it.size == SAVED_PARTS } ?: return null
            return if (session.isEmpty()) Route(node, id, name) else Route(node, id, name, Page.Session, session)
        }
    }
}

private const val SAVED_PARTS = 4

/** The computers of one machine as last read, and why the last read failed, while it does. */
internal data class Listing(val computers: List<Computer>? = null, val refusal: Refusal? = null)

/** The computers of a hub and of the machines linked to it, and the one that is open. Actions run in `scope`, so
 * leaving a screen never stops one halfway. */
internal class ComputersModel(
    private val api: ComputersApi, private val clocks: StateFlow<Map<String, Long>>, private val hubName: String, private val scope: CoroutineScope,
) {
    private var linked by mutableStateOf(emptyList<Machine>())
    private val listings = mutableStateMapOf<String, Listing>()
    private val readers = mutableMapOf<String, Reader>()
    private val machineReader = Reader(scope, ::readMachines)
    /** Why the hub did not tell its linked machines. */
    var machinesRefusal by mutableStateOf<Refusal?>(null)
        private set
    /** The hub's own node ID, once it told it. */
    var hubId by mutableStateOf<String?>(null)
        private set
    var route by mutableStateOf<Route?>(null)
        private set
    var control by mutableStateOf<ComputerControl?>(null)
        private set

    /** By session, the MCP servers it was last sent. They outlast `close`, as another pick stops the running servers. */
    val picks = mutableMapOf<String, Set<String>>()
    private var watching = false

    val machines get() = listOf(Machine(SELF_NODE, hubName)) + linked
    val refreshing get() = machineReader.reading || listings.keys.any { readers[it]?.reading == true }

    fun machine(node: String): Machine = machines.firstOrNull { it.id == node } ?: Machine(node, node, online = false)

    fun listing(node: String): Listing = listings[node] ?: Listing()

    fun computer(node: String, id: String): Computer? = listing(node).computers?.firstOrNull { it.id == id }

    /** Keeps what shows up to date until cancelled, and follows the open computer's turn. */
    suspend fun watch() {
        var before: Map<String, Long>? = null
        watching = true
        control?.wake()
        try {
            clocks.collect { now ->
                val known = before
                before = now
                if (known == null) refresh() else refresh((known.keys + now.keys).filter { known[it] != now[it] })
            }
        } finally {
            watching = false
            machineReader.stop()
            readers.values.forEach(Reader::stop)
            control?.rest()
        }
    }

    fun refresh() = refresh(machines.map(Machine::id))

    private fun refresh(nodes: List<String>) {
        machineReader.ask()
        nodes.forEach(::readComputers)
        control?.takeIf { SELF_NODE in nodes || it.node in nodes }?.refresh()
    }

    private suspend fun readMachines() {
        if (hubId == null) {
            refused { hubId = api.hubId() }
            control?.takeIf { it.node == SELF_NODE }?.refresh()
        }
        machinesRefusal = refused {
            val before = linked.filter(Machine::online).map(Machine::id)
            linked = api.machines()
            linked.filter { it.online && it.id !in before }.forEach { readComputers(it.id) }
        }?.takeUnless(Refusal::missingRoute)
    }

    private fun readComputers(node: String) {
        if (!machine(node).online) return
        readers.getOrPut(node) {
            Reader(scope) {
                val refusal = refused { listings[node] = Listing(api.list(node)) }
                if (refusal != null) listings[node] = listing(node).copy(refusal = refusal)
            }
        }.ask()
    }

    suspend fun start(node: String, computer: Computer): Computer = changed(node) { api.start(node, computer) }

    suspend fun stop(node: String, computer: Computer): Computer = changed(node) { api.stop(node, computer) }

    /** Shows the computer `change` answers, and lists again either way, as one that failed partway may have changed it. */
    private suspend fun changed(node: String, change: suspend () -> Computer): Computer = try {
        change().also { computer ->
            val others = listing(node).computers.orEmpty()
            listings[node] = Listing(if (others.any { it.id == computer.id }) others.map { if (it.id == computer.id) computer else it } else others + computer)
        }
    } finally {
        readComputers(node)
    }

    fun open(node: String, computer: Computer) = show(Route(node, computer.id, computer.name))

    fun show(next: Route) {
        val known = control
        if (known?.node != next.node || known.id != next.id) {
            known?.rest()
            control = ComputerControl(next.node, next.id, api, this, scope)
        }
        route = next
        control?.sessions?.open(next.session)
        if (known !== control && watching) control?.wake()
    }

    fun show(page: Page, session: String? = null) {
        route?.let { show(it.copy(page = page, session = session)) }
    }

    /** One step back, false from the list. */
    fun back(): Boolean {
        val current = route ?: return false
        if (current.page == Page.Computer) close() else show(Page.Computer)
        return true
    }

    /** Back to the list, forgetting every prompt and transcript of the computer that was open. */
    fun close() {
        control?.rest()
        control = null
        route = null
    }
}
