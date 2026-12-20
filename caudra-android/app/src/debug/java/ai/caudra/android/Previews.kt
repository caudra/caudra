package ai.caudra.android

import ai.caudra.android.network.Session
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview

private fun sampleSessions(): List<Session> {
    val now = System.currentTimeMillis()
    return listOf(
        Session("a", "self", "Review the checkout changes", "Storefront", "Can I update the delivery options before you publish?", "waiting", now - 120000),
        Session("b", "self", "Choose a cover photo", "Summer journal", "", "waiting", now - 420000),
        Session("c", "self", "Check the translated pages", "Storefront", "", "working", now - 600000),
        Session("d", "self", "Summarize last month’s orders", "Storefront", "", "finished", now - 3600000),
    )
}

@Preview(showBackground = true, widthDp = 360, heightDp = 740)
@Composable
private fun AttentionPreview() {
    CaudraTheme { Surface { Home(sampleSessions(), null, {}, {}) } }
}

@Preview(showBackground = true, widthDp = 412, heightDp = 820)
@Composable
private fun QuietPreview() {
    CaudraTheme(true) { Surface { Home(sampleSessions().drop(2), null, {}, {}) } }
}

@Preview(showBackground = true, widthDp = 412, heightDp = 820)
@Composable
private fun OfflinePreview() {
    CaudraTheme { Surface { OfflineHome(SavedSessions(System.currentTimeMillis(), sampleSessions())) {} } }
}

@Preview(showBackground = true, widthDp = 412, heightDp = 820)
@Composable
private fun WorkspacePreview() {
    CaudraTheme { Surface { Workspace(sampleSessions(), Filter.All, {}, {}) } }
}

@Preview(showBackground = true, widthDp = 360, heightDp = 740)
@Composable
private fun ConnectPreview() {
    CaudraTheme { Pairing(false, null, null) {} }
}
