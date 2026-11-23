package ai.caudra.quic

import android.content.Context
import android.net.ConnectivityManager
import expo.modules.kotlin.Promise
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import java.util.concurrent.ConcurrentHashMap
import uniffi.caudra_mobile_transport.PunchListener
import uniffi.caudra_mobile_transport.Punched
import uniffi.caudra_mobile_transport.QuicSocket
import uniffi.caudra_mobile_transport.SocketEvent
import uniffi.caudra_mobile_transport.SocketException
import uniffi.caudra_mobile_transport.SocketListener
import uniffi.caudra_mobile_transport.Unreached
import uniffi.caudra_mobile_transport.networkChanged
import uniffi.caudra_mobile_transport.pin
import uniffi.caudra_mobile_transport.prefer
import uniffi.caudra_mobile_transport.punch
import uniffi.caudra_mobile_transport.uniffiEnsureInitialized

private const val SOCKET_EVENT = "onSocketEvent"
private const val NETWORK_EVENT = "onNetworkChanged"

private fun Unreached.label() = when (this) {
  Unreached.NAME -> "name"
  Unreached.CERTIFICATE -> "certificate"
  Unreached.CONNECTION -> "connection"
  Unreached.NO_EXTENDED_CONNECT -> "noExtendedConnect"
  Unreached.TIMED_OUT -> "timedOut"
}

class QuicModule : Module() {
  private val sockets = ConcurrentHashMap<Int, QuicSocket>()
  private var watch: NetworkWatch? = null

  override fun definition() = ModuleDefinition {
    Name("CaudraQuic")
    Events(SOCKET_EVENT, NETWORK_EVENT)

    OnCreate {
      val context = appContext.reactContext ?: return@OnCreate
      val connectivity = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
      watch = NetworkWatch(connectivity, ::moved)
    }

    OnDestroy {
      watch?.stop()
      watch = null
      sockets.values.forEach { it.close() }
      sockets.clear()
    }

    Function("open") { id: Int, url: String, protocols: List<String> ->
      try {
        uniffiEnsureInitialized()
      } catch (error: Throwable) {
        throw openingFailure(error, Phase.PREFLIGHT)
      }
      sockets[id] = try {
        QuicSocket.open(url, protocols, emptyMap(), Listener(id))
      } catch (error: Throwable) {
        throw openingFailure(error, Phase.OPENING)
      }
    }

    Function("sendText") { id: Int, text: String ->
      sending { sockets[id]?.sendText(text) }
    }

    Function("sendBinary") { id: Int, data: ByteArray ->
      sending { sockets[id]?.sendBinary(data) }
    }

    Function("close") { id: Int, code: Int?, reason: String ->
      try {
        sockets[id]?.closeWith(code?.toUShort(), reason)
      } catch (error: SocketException) {
        throw RefusedException(error)
      }
    }

    Function("release") { id: Int ->
      sockets.remove(id)?.close()
    }

    AsyncFunction("punch") { url: String, headers: Map<String, String>, promise: Promise ->
      try {
        uniffiEnsureInitialized()
        punch(url, headers, Punch(promise))
      } catch (error: Throwable) {
        promise.resolve(failed(error.javaClass.simpleName))
      }
    }

    Function("prefer") { host: String, port: Int, candidates: List<String> ->
      try {
        uniffiEnsureInitialized()
        prefer(host, port.toUShort(), candidates)
      } catch (error: Throwable) {
        throw RefusedException(error)
      }
    }

    Function("pin") { host: String, port: Int, candidates: List<String> ->
      try {
        uniffiEnsureInitialized()
        pin(host, port.toUShort(), candidates)
      } catch (error: Throwable) {
        throw RefusedException(error)
      }
    }
  }

  /** Tells JavaScript of a message the socket cannot hold, which closes it as a WebSocket whose buffer is full closes. */
  private fun sending(send: () -> Unit?) {
    try {
      send()
    } catch (_: SocketException.Backlogged) {
      throw BackloggedException()
    } catch (error: SocketException) {
      throw RefusedException(error)
    }
  }

  /**
   * Runs on the connectivity thread, where nothing may throw, and may outlive the module's app context. Bindings that
   * fail the preflight move no socket and tell JavaScript nothing.
   */
  private fun moved() {
    try {
      uniffiEnsureInitialized()
      networkChanged()
      sendEvent(NETWORK_EVENT, emptyMap<String, Any?>())
    } catch (_: Throwable) {}
  }

  /** Runs on the library's runtime threads, so it only queues the event for JavaScript, and drops it once the module's app context is gone. */
  private inner class Listener(private val id: Int) : SocketListener {
    override fun onEvent(event: SocketEvent) {
      try {
        sendEvent(SOCKET_EVENT, body(event) + ("id" to id))
      } catch (_: Throwable) {}
    }
  }
}

/** Runs on the library's runtime threads, where resolving only queues the answer for JavaScript. */
private class Punch(private val promise: Promise) : PunchListener {
  override fun onPunched(punched: Punched) {
    promise.resolve(
      when (punched) {
        is Punched.Through -> mapOf("type" to "through", "address" to punched.address)
        is Punched.Missed -> mapOf("type" to "missed")
        is Punched.Failed -> failed(punched.reason)
      },
    )
  }
}

private fun failed(reason: String): Map<String, Any?> = mapOf("type" to "failed", "reason" to reason)

private fun body(event: SocketEvent): Map<String, Any?> = when (event) {
  is SocketEvent.Opened -> mapOf("type" to "opened", "protocol" to event.protocol, "direct" to event.direct)
  is SocketEvent.Unanswered -> mapOf("type" to "unanswered", "unreached" to event.unreached.label(), "reason" to event.reason)
  is SocketEvent.Text -> mapOf("type" to "text", "text" to event.text)
  is SocketEvent.Binary -> mapOf("type" to "binary", "data" to event.data)
  is SocketEvent.Closed -> mapOf("type" to "closed", "code" to event.code.toInt(), "reason" to event.reason, "clean" to event.clean)
}
