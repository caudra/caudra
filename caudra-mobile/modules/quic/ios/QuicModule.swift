import ExpoModulesCore
import Network

private let socketEvent = "onSocketEvent"
private let networkEvent = "onNetworkChanged"

final class UnavailableException: GenericException<String> {
  override var code: String { "ERR_QUIC_UNAVAILABLE" }
  override var reason: String { param }
}

final class RefusedException: GenericException<String> {
  override var code: String { "ERR_QUIC_REFUSED" }
  override var reason: String { param }
}

final class BackloggedException: Exception {
  override var code: String { "ERR_QUIC_BACKLOGGED" }
  override var reason: String { "The socket holds all it may of what it has not sent" }
}

private func label(_ unreached: Unreached) -> String {
  switch unreached {
  case .name: "name"
  case .certificate: "certificate"
  case .connection: "connection"
  case .noExtendedConnect: "noExtendedConnect"
  case .timedOut: "timedOut"
  }
}

private func body(_ event: SocketEvent) -> [String: Any] {
  switch event {
  case let .opened(chosen, direct): ["type": "opened", "protocol": chosen, "direct": direct]
  case let .unanswered(unreached, reason): ["type": "unanswered", "unreached": label(unreached), "reason": reason]
  case let .text(text): ["type": "text", "text": text]
  case let .binary(data): ["type": "binary", "data": data]
  case let .closed(code, reason, clean): ["type": "closed", "code": Int(code), "reason": reason, "clean": clean]
  }
}

/// Runs on the library's runtime threads, so it only queues the event for JavaScript.
private final class Listener: SocketListener, @unchecked Sendable {
  private let id: Int
  private weak var module: QuicModule?

  init(id: Int, module: QuicModule) {
    self.id = id
    self.module = module
  }

  func onEvent(event: SocketEvent) {
    var payload = body(event)
    payload["id"] = id
    module?.sendEvent(socketEvent, payload)
  }
}

/// What a move compares of a path. The gateways tell two Wi-Fi networks apart, which share a status and an interface.
private struct Route: Equatable {
  let status: NWPath.Status
  let interfaces: [NWInterface]
  let gateways: [NWEndpoint]
}

public final class QuicModule: Module {
  private var sockets: [Int: QuicSocket] = [:]
  private let lock = NSLock()
  private let monitor = NWPathMonitor()
  private var seen: Route?

  public func definition() -> ModuleDefinition {
    Name("CaudraQuic")
    Events(socketEvent, networkEvent)

    OnCreate {
      monitor.pathUpdateHandler = { [weak self] path in self?.see(path) }
      monitor.start(queue: DispatchQueue(label: "ai.caudra.quic.network"))
    }

    OnDestroy {
      monitor.cancel()
      lock.withLock { sockets.removeAll() }
    }

    Function("open") { (id: Int, url: String, protocols: [String]) in
      let socket: QuicSocket
      do {
        socket = try QuicSocket.open(url: url, protocols: protocols, headers: [:], listener: Listener(id: id, module: self))
      } catch let SocketError.Unavailable(reason) {
        throw UnavailableException(reason)
      } catch {
        throw RefusedException(String(describing: type(of: error)))
      }
      lock.withLock { sockets[id] = socket }
    }

    Function("sendText") { (id: Int, text: String) in
      try sending(id) { try $0.sendText(text: text) }
    }

    Function("sendBinary") { (id: Int, data: Data) in
      try sending(id) { try $0.sendBinary(data: data) }
    }

    Function("close") { (id: Int, code: Int?, reason: String) in
      do {
        try socket(id)?.closeWith(code: code.map { UInt16(truncatingIfNeeded: $0) }, reason: reason)
      } catch {
        throw RefusedException(String(describing: type(of: error)))
      }
    }

    Function("release") { (id: Int) in
      _ = lock.withLock { sockets.removeValue(forKey: id) }
    }
  }

  private func socket(_ id: Int) -> QuicSocket? {
    lock.withLock { sockets[id] }
  }

  /// Tells JavaScript of a message the socket cannot hold, which closes it as a WebSocket whose buffer is full closes.
  private func sending(_ id: Int, _ send: (QuicSocket) throws -> Void) throws {
    guard let socket = socket(id) else { return }
    do {
      try send(socket)
    } catch SocketError.Backlogged {
      throw BackloggedException()
    } catch {
      throw RefusedException(String(describing: type(of: error)))
    }
  }

  /// The path in use when the monitor starts is no change. A later path is one when its route differs, so an update of
  /// only its cost, constraints or DNS moves no socket.
  private func see(_ path: NWPath) {
    let now = Route(status: path.status, interfaces: path.availableInterfaces, gateways: path.gateways)
    let before = seen
    seen = now
    guard let before, before != now else { return }
    guard (try? networkChanged()) != nil else { return }
    sendEvent(networkEvent, [:])
  }
}
