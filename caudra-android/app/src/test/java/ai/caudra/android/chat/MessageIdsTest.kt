package ai.caudra.android.chat

import java.math.BigInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MessageIdsTest {
    @Test fun encodesTheWebClientsUuidV7Fixture() {
        val uuid = BigInteger("01890a5dac96774bbcceb302099a8057", 16)
        assertEquals("msg_01h455vb4pex5vsknk084sn02q", MessageIds.encode(uuid))
    }

    @Test fun aMessageIdTellsWhenItWasMade() {
        assertEquals(0x01890a5dac96, MessageIds.createdAt("msg_01h455vb4pex5vsknk084sn02q"))
        val before = System.currentTimeMillis()
        assertTrue(MessageIds.createdAt(MessageIds.next())!! >= before)
        for (id in listOf("m1", "msg_7zzzzzzzzzzzzzzzzzzzzzzzzz", "msg_00000000000000000000000000", "msg_8zzzzzzzzzzzzzzzzzzzzzzzzz",
            "msg_01h455vb4pex5vsknk084sn02i")) assertNull(MessageIds.createdAt(id))
    }

    @Test fun sameMillisecondMessagesStayInOrder() {
        assertTrue(List(1000) { MessageIds.next() }.zipWithNext().all { (first, next) -> first < next })
    }
}
