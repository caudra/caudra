package ai.caudra.push

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

private const val OWN = "ai.caudra.android"
private const val NTFY = "io.heckel.ntfy"

class GoogleRegistrationTest {
  @Test fun aPlayServicesErrorBecomesAGoogleFailure() {
    assertEquals("GOOGLE:PHONE_REGISTRATION_ERROR", googleFailure("PHONE_REGISTRATION_ERROR", OWN, OWN))
  }

  @Test fun anAnswerWithoutAnErrorIsNoFailure() {
    assertNull(googleFailure(null, OWN, OWN))
    assertNull(googleFailure(" ", OWN, OWN))
  }

  @Test fun aLateErrorAfterSwitchingDistributorIsNoFailure() {
    assertNull(googleFailure("PHONE_REGISTRATION_ERROR", NTFY, OWN))
    assertNull(googleFailure("PHONE_REGISTRATION_ERROR", null, OWN))
  }
}
