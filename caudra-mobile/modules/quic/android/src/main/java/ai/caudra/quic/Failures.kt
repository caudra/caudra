package ai.caudra.quic

import expo.modules.kotlin.exception.CodedException
import uniffi.caudra_mobile_transport.SocketException

private const val UNAVAILABLE = "ERR_QUIC_UNAVAILABLE"
private const val REFUSED = "ERR_QUIC_REFUSED"
private const val BACKLOGGED = "ERR_QUIC_BACKLOGGED"
private const val JNA_NATIVE = "com.sun.jna.Native"
private const val CLASS_INITIALIZER = "<clinit>"

internal class UnavailableException(reason: String) : CodedException(UNAVAILABLE, reason, null)

/** Names the failure by its class alone, so no URL or protocol reaches JavaScript. */
internal class RefusedException(error: Throwable) : CodedException(REFUSED, error.javaClass.simpleName, null)

internal class BackloggedException : CodedException(BACKLOGGED, "The socket holds all it may of what it has not sent", null)

/** Where an opening failed. */
internal enum class Phase {
  /** `uniffiEnsureInitialized`, which loads the library and checks its bindings, and sends nothing. */
  PREFLIGHT,

  /** `QuicSocket.open`, whose Rust constructor may have begun the opening before a later step failed. */
  OPENING,
}

/**
 * What JavaScript hears of an opening that threw in `phase`. Only a failure that proves nothing went out is
 * unavailable, so the app opens a WebSocket instead: the library refusing to start, or, in the preflight, the library,
 * its bindings or JNA never loading. Anything else is refused, as the opening may have gone out.
 */
internal fun openingFailure(error: Throwable, phase: Phase): CodedException = when {
  error is SocketException.Unavailable -> UnavailableException(error.reason)
  phase == Phase.PREFLIGHT && neverLoaded(error) -> UnavailableException(error.javaClass.simpleName)
  else -> RefusedException(error)
}

/**
 * A `LinkageError`: `UnsatisfiedLinkError`, `NoClassDefFoundError` on a later try, or the
 * `ExceptionInInitializerError` that UniFFI's contract and checksum checks raise from their class initializer. Or the
 * plain `Error` that JNA's `Native` class initializer throws when its native part is another version.
 */
private fun neverLoaded(error: Throwable): Boolean =
  error is LinkageError ||
    (error.javaClass == Error::class.java &&
      error.stackTrace.any { it.className == JNA_NATIVE && it.methodName == CLASS_INITIALIZER })
