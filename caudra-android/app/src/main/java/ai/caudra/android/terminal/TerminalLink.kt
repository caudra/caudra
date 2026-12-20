package ai.caudra.android.terminal

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.json
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.IOException
import java.net.ProtocolException
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.yield
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.Buffer
import okio.ByteString
import org.json.JSONObject

internal const val TERMINALS = "/api/n/self/terminals"
private const val PROTOCOL = "caudra.terminal"
private const val CONTROL = 0
private const val DATA = 1
private const val CHUNK = 64 * 1024
private const val MAX_REPLAY = 2 * 1024 * 1024 + CHUNK
private const val MAX_INPUT_BODY = CHUNK - 1
private const val MAX_PENDING = 64 * 1024
private const val MAX_DIMENSION = 1000
private const val EXITED = 4404
private const val BEHIND = 4408
private const val FIRST_RETRY_MS = 250L
private const val MAX_RETRY_MS = 4000L
private const val BAD_FRAME = "Invalid terminal frame."
private val inputLifetime = TimeUnit.MINUTES.toNanos(1)

private fun JSONObject.count(name: String): Long = when (val value = opt(name)) {
    is Long -> value
    is Int -> value.toLong()
    else -> -1L
}.takeIf { it >= 0 } ?: throw ProtocolException(BAD_FRAME)

internal class TerminalReplay(start: Long = 0L) {
    private val pending = Buffer()
    var cursor = start
        private set
    var live = false
        private set

    fun accept(frame: ByteString, output: (ByteArray, Boolean) -> Unit): Long? {
        if (frame.size !in 2..CHUNK + 1) throw ProtocolException(BAD_FRAME)
        when (frame[0].toInt()) {
            DATA -> {
                val length = frame.size - 1
                if (live) {
                    if (cursor > Long.MAX_VALUE - length) throw ProtocolException(BAD_FRAME)
                    val bytes = ByteArray(length)
                    frame.copyInto(1, bytes, 0, length)
                    output(bytes, false)
                    cursor += length
                } else {
                    if (pending.size + length > MAX_REPLAY) throw ProtocolException(BAD_FRAME)
                    pending.write(frame, 1, length)
                }
            }
            CONTROL -> {
                val notice = json(frame.substring(1).utf8())
                when {
                    notice.has("cursor") -> resume(notice, output)
                    notice.length() != 1 -> throw ProtocolException(BAD_FRAME)
                    notice.has("inputAck") -> return notice.count("inputAck")
                    notice.has("echoAck") -> notice.count("echoAck")
                    notice.opt("pong") is Number -> Unit
                    notice.opt("open") is JSONObject || notice.opt("openRefused") is JSONObject -> Unit
                    else -> throw ProtocolException(BAD_FRAME)
                }
            }
            else -> throw ProtocolException(BAD_FRAME)
        }
        return null
    }

    private fun resume(notice: JSONObject, output: (ByteArray, Boolean) -> Unit) {
        if (live) return
        val end = notice.count("cursor")
        val truncated = notice.opt("truncated") as? Boolean ?: throw ProtocolException(BAD_FRAME)
        val unanswered = if (notice.has("unanswered")) notice.count("unanswered") else 0L
        if (unanswered > pending.size) throw ProtocolException(BAD_FRAME)
        if (truncated) output(byteArrayOf(0x18, 0x1b, 0x63), true)
        if (pending.size > unanswered) output(pending.readByteArray(pending.size - unanswered), true)
        if (unanswered > 0) output(pending.readByteArray(), false)
        cursor = end
        live = true
    }
}

private class TerminalSocket : WebSocketListener() {
    val frames = Channel<ByteString?>(32)
    var code = 0

    override fun onOpen(webSocket: WebSocket, response: Response) {
        if (response.header("Sec-WebSocket-Protocol") == PROTOCOL) frames.trySend(null)
        else frames.close(ProtocolException(BAD_FRAME))
    }

    override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
        if (bytes.size > CHUNK + 1) frames.close(ProtocolException(BAD_FRAME))
        else frames.trySendBlocking(bytes)
    }

    override fun onMessage(webSocket: WebSocket, text: String) {
        frames.close(ProtocolException(BAD_FRAME))
    }

    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
        this.code = code
        frames.close()
    }

    override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
        frames.close()
    }
}

private data class Size(val cols: Int, val rows: Int, val cellWidth: Int, val cellHeight: Int) {
    fun json(): JSONObject = JSONObject().put("cols", cols).put("rows", rows)
        .put("cellWidth", cellWidth).put("cellHeight", cellHeight)
        .put("pixelWidth", cols * cellWidth).put("pixelHeight", rows * cellHeight)
}

private class Input(val seq: Long, val frame: ByteString, val at: Long)

class TerminalLink(
    private val client: ServerClient,
    private val server: Server,
    id: Long,
    val title: String,
) {
    private val path = "$TERMINALS/$id"
    private val identity = UUID.randomUUID().toString()
    private val size = MutableStateFlow<Size?>(null)
    private val pending = ArrayDeque<Input>()
    private var next = 1L
    private var keptBytes = 0
    private var socket: WebSocket? = null
    private var running = false

    var status by mutableStateOf("Connecting…")
        private set
    val connected: Boolean get() = status.isEmpty()

    fun resize(cols: Int, rows: Int, cellWidth: Int = 0, cellHeight: Int = 0) {
        if (cols in 1..MAX_DIMENSION && rows in 1..MAX_DIMENSION) {
            size.value = Size(cols, rows, cellWidth, cellHeight)
        }
    }

    fun input(text: String): Boolean = input(text.encodeToByteArray())

    fun input(bytes: ByteArray): Boolean {
        if (!running || bytes.isEmpty()) return false
        val current = socket
        if (current == null && bytes.size > MAX_PENDING - keptBytes) {
            status = "Input queue full. Wait for the terminal to reconnect."
            return false
        }
        val now = System.nanoTime()
        for (start in bytes.indices step MAX_INPUT_BODY) {
            val length = minOf(MAX_INPUT_BODY, bytes.size - start)
            val frame = Buffer().writeByte(DATA).write(bytes, start, length).readByteString()
            pending.addLast(Input(next++, frame, now))
            keptBytes += length
            while (keptBytes > MAX_PENDING) dropFirst()
            if (current != null && !current.send(frame)) current.cancel()
        }
        return true
    }

    private fun dropFirst() {
        keptBytes -= pending.removeFirst().frame.size - 1
    }

    private fun hello(connection: WebSocket, cursor: Long) {
        val now = System.nanoTime()
        while (pending.isNotEmpty() && now - pending.first().at > inputLifetime) dropFirst()
        val hello = JSONObject().put("client", identity).put("seq", pending.firstOrNull()?.seq ?: next)
            .put("cursor", cursor).put("mode", "raw")
        val control = Buffer().writeByte(CONTROL).writeUtf8(JSONObject().put("hello", hello).toString())
        if (!connection.send(control.readByteString())) throw IOException()
        for (input in pending) if (!connection.send(input.frame)) throw IOException()
        socket = connection
    }

    suspend fun run(output: (bytes: ByteArray, replay: Boolean) -> Unit) {
        status = "Connecting…"
        running = true
        var cursor = 0L
        var retry = FIRST_RETRY_MS
        try {
            while (currentCoroutineContext().isActive) {
                val replay = TerminalReplay(cursor)
                val code = try {
                    connect(replay, output)
                } catch (error: ServerError) {
                    when (error.status) {
                        404 -> EXITED
                        in 400..403 -> {
                            status = error.message ?: "Connection refused."
                            return
                        }
                        else -> 0
                    }
                } catch (_: IOException) {
                    0
                }
                if (code == EXITED) {
                    status = "Terminal exited."
                    return
                }
                status = "Reconnecting…"
                cursor = replay.cursor
                if (replay.live) retry = FIRST_RETRY_MS
                if (code == BEHIND && replay.live) continue
                delay(retry)
                retry = (retry * 2).coerceAtMost(MAX_RETRY_MS)
            }
        } finally {
            running = false
            if (connected) status = "Disconnected."
            pending.clear()
            keptBytes = 0
        }
    }

    private suspend fun connect(replay: TerminalReplay, output: (ByteArray, Boolean) -> Unit): Int = coroutineScope {
        val value = json(client.request(server, "POST", "$path/ticket")).getString("ticket")
        val listener = TerminalSocket()
        val connection = client.socket(server, "$path/connect", listOf(PROTOCOL, "caudra.ticket.$value"), listener)
        val resizing = launch {
            size.filterNotNull().collect { dimensions ->
                client.request(server, "PUT", path, dimensions.json())
            }
        }
        try {
            for (frame in listener.frames) {
                if (frame == null) {
                    hello(connection, replay.cursor)
                    continue
                }
                val ack = replay.accept(frame, output)
                if (ack != null) while (pending.isNotEmpty() && pending.first().seq <= ack) dropFirst()
                if (replay.live) {
                    status = ""
                    yield()
                }
            }
            listener.code
        } finally {
            socket = null
            resizing.cancel()
            listener.frames.cancel()
            connection.cancel()
        }
    }
}
