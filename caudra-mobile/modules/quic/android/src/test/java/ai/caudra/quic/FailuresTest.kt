package ai.caudra.quic

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test
import uniffi.caudra_mobile_transport.SocketException

private const val UNAVAILABLE = "ERR_QUIC_UNAVAILABLE"
private const val REFUSED = "ERR_QUIC_REFUSED"
private const val SECRET_URL = "wss://quiet-otter.d.caudra.net/api/acp?ticket=secret"
private const val JNA_MISMATCH = "There is an incompatible JNA native library installed on this system"

class FailuresTest {
  private fun codeOf(error: Throwable, phase: Phase) = openingFailure(error, phase).code

  private fun neverLoaded() = listOf(
    UnsatisfiedLinkError("libcaudra_mobile_transport.so"),
    NoClassDefFoundError("UniffiLib"),
    ExceptionInInitializerError(RuntimeException("UniFFI API checksum mismatch")),
    jnaMismatch(),
  )

  private fun jnaMismatch() = Error(JNA_MISMATCH).apply {
    stackTrace = arrayOf(StackTraceElement("com.sun.jna.Native", "<clinit>", "Native.java", 235))
  }

  @Test
  fun a_library_that_cannot_start_is_unavailable_in_either_phase() {
    for (phase in Phase.entries) {
      assertEquals(UNAVAILABLE, codeOf(SocketException.Unavailable("no runtime"), phase))
    }
  }

  @Test
  fun a_library_bindings_or_jna_that_never_loaded_are_unavailable_in_the_preflight() {
    for (error in neverLoaded()) {
      assertEquals(error.javaClass.simpleName, UNAVAILABLE, codeOf(error, Phase.PREFLIGHT))
    }
  }

  @Test
  fun the_same_failures_once_the_opening_began_are_refused() {
    for (error in neverLoaded()) {
      assertEquals(error.javaClass.simpleName, REFUSED, codeOf(error, Phase.OPENING))
    }
  }

  @Test
  fun a_plain_error_from_elsewhere_in_the_preflight_is_refused() {
    assertEquals(REFUSED, codeOf(Error(JNA_MISMATCH), Phase.PREFLIGHT))
  }

  @Test
  fun a_socket_the_library_refused_is_refused() {
    assertEquals(REFUSED, codeOf(SocketException.Protocol(0u), Phase.OPENING))
  }

  @Test
  fun any_other_failure_is_refused_without_its_message() {
    val failure = openingFailure(IllegalStateException(SECRET_URL), Phase.OPENING)
    assertEquals(REFUSED, failure.code)
    assertFalse(failure.message.orEmpty().contains(SECRET_URL))
  }
}
