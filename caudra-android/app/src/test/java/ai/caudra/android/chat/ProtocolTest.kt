package ai.caudra.android.chat

import kotlinx.coroutines.async
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class ProtocolTest {
    private val written = mutableListOf<JSONObject>()
    private val peer = RpcPeer { written += JSONObject(it); true }
    private fun RpcPeer.receive(text: String) = parseFrame(text)?.let { receive(it) }

    @Test fun nativeQuestionsAndChildSessionsRequireStructuredOutput() {
        val meta = initializeParams().getJSONObject("clientCapabilities").getJSONObject("_meta")
        assertEquals(4, meta.length())
        assertTrue(meta.getBoolean("caudra/childWork"))
        assertTrue(meta.getBoolean("caudra/childSessions"))
        assertEquals(1, meta.getInt("caudra/structuredOutput"))
        assertTrue(meta.getBoolean("caudra/nativeQuestions"))
    }

    @Test fun responsesSettleTheRequestTheyAnswer() = runTest(UnconfinedTestDispatcher()) {
        val first = async { peer.request("a", JSONObject()) }
        val second = async { peer.request("b", JSONObject()) }
        assertNull(peer.receive("""{"jsonrpc":"2.0","id":1,"result":{"value":2}}"""))
        assertNull(peer.receive("""{"jsonrpc":"2.0","id":0,"result":null}"""))
        assertEquals(2, second.await().getInt("value"))
        assertEquals(0, first.await().length())
        assertEquals(listOf("a", "b"), written.map { it.getString("method") })
    }

    @Test fun errorsCarryTheServersReason() = runTest(UnconfinedTestDispatcher()) {
        val asked = async { runCatching { peer.request("a", JSONObject()) } }
        peer.receive("""{"jsonrpc":"2.0","id":0,"error":{"code":-32000,"message":"Refused","data":{"details":"busy"}}}""")
        val error = asked.await().exceptionOrNull() as RpcError
        assertEquals("Refused: busy", error.message)
        assertEquals(-32000, error.code)
    }

    @Test fun aGuessedFolderSaysWhereToAnswer() = runTest(UnconfinedTestDispatcher()) {
        val asked = async { runCatching { peer.request("a", JSONObject()) } }
        val text = "The folder /work/website looks like the project Website"
        peer.receive("""{"jsonrpc":"2.0","id":0,"error":{"code":-32602,"message":"$text","data":{"details":"$text","kind":"confirmProject",
            "folder":"/work/website","localId":"l","project":{"id":"p","name":"Website"},"space":{"id":"spc_a","path":"Client"}}}}""")
        assertEquals("This folder looks like the project \"Website\" in \"Client\". " +
            "Open it in the web UI or in a terminal and say whether it belongs to that project.", asked.await().exceptionOrNull()?.message)
    }

    @Test fun closingFailsEveryWaitingRequestAndRefusesNewOnes() = runTest(UnconfinedTestDispatcher()) {
        val asked = async { runCatching { peer.request("a", JSONObject()) } }
        peer.close(ConnectionLost(NOT_SENT))
        assertTrue(asked.await().exceptionOrNull() is ConnectionLost)
        try {
            peer.request("b", JSONObject())
            fail()
        } catch (_: ConnectionLost) {
        }
        assertFalse(peer.respond(RpcId.Number(1), JSONObject()))
    }

    @Test fun requestsAndNotificationsKeepTheirIds() {
        val request = peer.receive("""{"jsonrpc":"2.0","id":"x","method":"m","params":{"a":1}}""") as Inbound.Request
        assertEquals(RpcId.Text("x"), request.id)
        assertEquals(RpcId.Number(7), (peer.receive("""{"id":7,"method":"m"}""") as Inbound.Request).id)
        assertTrue(peer.receive("""{"method":"n","params":{}}""") is Inbound.Notification)
        assertNull(peer.receive("not json"))
        peer.respond(request.id, JSONObject().put("ok", true))
        assertEquals("x", written.single().getString("id"))
    }

    @Test fun socketsNameTheirSessionOnlyOffTheServersOwnNode() {
        assertEquals("/api/acp?node=self", socketPath(SELF_NODE, "s1"))
        assertEquals("/api/acp?node=node_a&session=s%201", socketPath("node_a", "s 1"))
    }
}
