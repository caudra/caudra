package ai.caudra.push

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class GoogleRegistrationTest {
  @Test fun aPlayServicesErrorBecomesAGoogleFailure() {
    assertEquals("GOOGLE:PHONE_REGISTRATION_ERROR", googleFailure("PHONE_REGISTRATION_ERROR"))
  }

  @Test fun anAnswerWithoutAnErrorIsNoFailure() {
    assertNull(googleFailure(null))
    assertNull(googleFailure(" "))
  }
}
