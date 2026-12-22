package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.SectionTitle
import ai.caudra.android.review.Tone
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle

private const val LIST = "list"
private const val REFRESH = "Refresh computers"

/** The computers of the hub and its linked machines, and Caudra inside the one that is open. */
@Composable
internal fun Computers(model: ComputersModel, close: () -> Unit) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var saved by rememberSaveable { mutableStateOf(emptyList<String>()) }
    LaunchedEffect(model) {
        if (model.route == null) Route.restore(saved)?.let(model::show)
        snapshotFlow { model.route }.collect { saved = it?.save().orEmpty() }
    }
    LaunchedEffect(model, lifecycle) { lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { model.watch() } }
    val back = { if (!model.back()) close() }
    BackHandler(onBack = back)
    val route = model.route
    val control = model.control
    val pages = rememberSaveableStateHolder()
    pages.SaveableStateProvider(route?.let { "${it.page} ${it.node} ${it.id} ${it.session}" } ?: LIST) {
        if (route == null || control == null) ComputerList(model, back)
        else {
            val name = control.computer?.name ?: route.name
            val place = placeText(name, model.machine(route.node).name)
            val open = control.sessions.opened
            when (route.page) {
                Page.Computer -> ComputerScreen(model, control, name, back)
                Page.Access -> ModelAccessScreen(control, back)
                Page.NewSession -> NewSessionScreen(control, place, back)
                Page.Session -> if (open != null) SessionScreen(control, open, place, back)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ComputerList(model: ComputersModel, back: () -> Unit) {
    ComputerPage(COMPUTERS, back, actions = { IconButton(model::refresh, enabled = !model.refreshing) { Icon(Icons.Rounded.Refresh, REFRESH) } }) {
        PullToRefreshBox(model.refreshing, model::refresh, Modifier.fillMaxSize()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = gutter)) {
                model.machinesRefusal?.let { refusal ->
                    item("machines") { Notice("$MACHINES_UNREAD ${refusal.text}", Modifier.padding(gutter), Tone.Warning) }
                }
                for (machine in model.machines) machine(machine, model.listing(machine.id)) { model.open(machine.id, it) }
            }
        }
    }
}

private fun LazyListScope.machine(machine: Machine, listing: Listing, open: (Computer) -> Unit) {
    item("title ${machine.id}") { SectionTitle(machine.name) }
    item("state ${machine.id}") { MachineState(machine, listing) }
    items(listing.computers.orEmpty(), { "${machine.id} ${it.id}" }) { computer -> ComputerRow(computer, machine, open) }
}

/** What there is to say of a machine besides its computers. */
@Composable
private fun MachineState(machine: Machine, listing: Listing) {
    val refusal = listing.refusal
    val inset = Modifier.padding(horizontal = gutter)
    when {
        !machine.online -> Notice(if (listing.computers == null) OFFLINE_UNLISTED else OFFLINE_LISTED, inset, Tone.Warning)
        refusal != null && (refusal.reason == UNAVAILABLE || refusal.missingRoute) ->
            Notice(if (machine.id == SELF_NODE) HUB_UNSUPPORTED else MACHINE_UNSUPPORTED, inset)
        refusal != null -> Notice(refusal.text, inset, Tone.Danger)
        listing.computers == null -> Loading(LOADING_COMPUTERS)
        listing.computers.isEmpty() -> Muted(NO_COMPUTERS, Modifier.padding(horizontal = 20.dp))
    }
}

@Composable
private fun ComputerRow(computer: Computer, machine: Machine, open: (Computer) -> Unit) {
    ListItem(
        headlineContent = { Text(computer.name) },
        supportingContent = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(machine.name)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Pill(computer.state.label, computer.state.tone)
                    if (!machine.online) Pill(OFFLINE, PillTone.Warn)
                }
            }
        },
        leadingContent = { Icon(Icons.Rounded.Computer, null) },
        modifier = Modifier.clickable { open(computer) },
    )
}
