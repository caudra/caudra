import Foundation
import UserNotifications

/// Where the relay puts the encrypted Web Push body, base64url-encoded, in the APNs payload.
private let messageKey = "wp"
private let urlKey = "url"
private let instanceKey = "instance"

/// What caudra serve encrypts into each push.
private struct PushPayload: Decodable {
  let id: String
  let title: String
  let body: String
  let url: String
}

/// Replaces the relay's generic text with the decrypted push, and leaves it in place on any failure.
final class NotificationService: UNNotificationServiceExtension {
  override func didReceive(_ request: UNNotificationRequest, withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
    contentHandler(decrypted(request.content) ?? request.content)
  }

  private func decrypted(_ content: UNNotificationContent) -> UNNotificationContent? {
    guard let encoded = content.userInfo[messageKey] as? String,
          let message = Data(base64URLEncoded: encoded),
          let privateKey = try? PushKeys.storedPrivateKey(),
          let secrets = try? PushKeys.authSecrets() else { return nil }
    for (instance, secret) in secrets {
      guard let plaintext = try? decryptWebPush(message, privateKey: privateKey, authSecret: secret) else { continue }
      guard let payload = try? JSONDecoder().decode(PushPayload.self, from: plaintext),
            let shown = content.mutableCopy() as? UNMutableNotificationContent else { return nil }
      shown.title = payload.title
      shown.body = payload.body
      shown.threadIdentifier = payload.id
      shown.userInfo = [urlKey: payload.url, instanceKey: instance]
      return shown
    }
    return nil
  }
}
