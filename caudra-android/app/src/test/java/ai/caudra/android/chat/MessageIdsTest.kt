package ai.caudra.android.chat

import java.math.BigInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class MessageIdsTest {
    @Test fun encodesTheWebClientsUuidV7Fixture() {
        val uuid = BigInteger("01890a5dac96774bbcceb302099a8057", 16)
        assertEquals("msg_01h455vb4pex5vsknk084sn02q", MessageIds.encode(uuid))
    }

    @Test fun sameMillisecondMessagesStayInOrder() {
        assertTrue(List(1000) { MessageIds.next() }.zipWithNext().all { (first, next) -> first < next })
    }
}
