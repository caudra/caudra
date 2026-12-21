package ai.caudra.android.chat

import java.math.BigInteger
import java.security.SecureRandom

private const val ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
private const val COUNTER_BITS = 74
private const val LOW_BITS = 62
private val lowMask = BigInteger.ONE.shiftLeft(LOW_BITS) - BigInteger.ONE

internal object MessageIds {
    private val random = SecureRandom()
    private var timestamp = -1L
    private var counter = BigInteger.ZERO

    @Synchronized fun next(): String {
        val now = System.currentTimeMillis()
        if (now > timestamp) {
            timestamp = now
            counter = BigInteger(COUNTER_BITS, random)
        } else {
            counter += BigInteger.ONE
            if (counter.bitLength() > COUNTER_BITS) {
                timestamp++
                counter = BigInteger.ZERO
            }
        }
        val high = (timestamp shl 16) or 0x7000L or counter.shiftRight(LOW_BITS).toLong()
        val uuid = BigInteger.valueOf(high).shiftLeft(64).setBit(63).or(counter.and(lowMask))
        return encode(uuid)
    }

    internal fun encode(uuid: BigInteger) = buildString {
        append("msg_")
        for (index in 25 downTo 0) append(ALPHABET[uuid.shiftRight(index * 5).toInt() and 31])
    }
}
