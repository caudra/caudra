package ai.caudra.android.chat

import java.math.BigInteger
import java.security.SecureRandom

private const val ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
private const val COUNTER_BITS = 74
private const val LOW_BITS = 62
private const val TIME_DIGITS = 10
private const val VERSION = 7
private const val VARIANT = 2
private val messageId = Regex("msg_([0-7][0-9a-hjkmnp-tv-z]{25})")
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

    fun createdAt(id: String): Long? {
        val digits = messageId.matchEntire(id)?.groupValues?.get(1)?.map(ALPHABET::indexOf) ?: return null
        if (digits[TIME_DIGITS] shr 1 != VERSION || (digits[TIME_DIGITS + 3] shr 2) and 3 != VARIANT) return null
        return digits.take(TIME_DIGITS).fold(0L) { time, digit -> (time shl 5) or digit.toLong() }
    }

    internal fun encode(uuid: BigInteger) = buildString {
        append("msg_")
        for (index in 25 downTo 0) append(ALPHABET[uuid.shiftRight(index * 5).toInt() and 31])
    }
}
