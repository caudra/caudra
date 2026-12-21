package ai.caudra.android

import ai.caudra.android.network.LockDelay
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class LockTimerTest {
    private var locks = 0
    private val timer = LockTimer { locks++ }

    @Test fun quickReturnsCancelTheOldDeadlineAndSleepCountsTowardTheNextOne() {
        timer.start(0)
        assertEquals(60_000L, timer.stop(10, LockDelay.Minute))
        timer.start(60_009)
        timer.expire(60_010)
        assertEquals(0, locks)
        timer.stop(70_000, LockDelay.Minute)
        timer.start(130_000)
        timer.expire(130_001)
        assertEquals(1, locks)
    }

    @Test fun dayDelayLocksExactlyTwentyFourHoursAfterLeaving() {
        val day = TimeUnit.DAYS.toMillis(1)
        timer.start(0)
        assertEquals(day, timer.stop(1, LockDelay.Day))
        timer.expire(day)
        assertEquals(0, locks)
        timer.start(day + 1)
        assertEquals(1, locks)
    }

    @Test fun onlyLeavingTheLastProtectedWindowStartsTheTimer() {
        timer.start(0)
        timer.start(1)
        assertNull(timer.stop(2, LockDelay.Immediate))
        assertEquals(0, locks)
        timer.stop(3, LockDelay.Immediate)
        assertEquals(1, locks)
    }

    @Test fun backgroundExpiryLocksWithoutWaitingForAResumeButRotationDoesNot() {
        timer.start(0)
        timer.stop(1, null)
        timer.start(5_000_000)
        assertEquals(0, locks)
        timer.stop(5_000_000, LockDelay.Five)
        timer.expire(5_300_000)
        assertEquals(1, locks)
    }
}
