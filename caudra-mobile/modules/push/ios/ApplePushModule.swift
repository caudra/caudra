import ExpoModulesCore
import UserNotifications

private let event = "onPushEvent"
private let openedType = "opened"
private let testIdentifier = "local-test"
private let testTitle = "Caudra notifications"
private let testBody = "This is a local test from this phone, not a push from your server."
private let testPath = "/settings"
private let allowedStatuses: Set<UNAuthorizationStatus> = [.authorized, .provisional, .ephemeral]

public final class ApplePushModule: Module {
  public func definition() -> ModuleDefinition {
    Name("CaudraApplePush")
    Events(event)

    Constant("topic") { Bundle.main.bundleIdentifier ?? "" }

    OnCreate {
      NotificationCenter.default.addObserver(self, selector: #selector(handleOpened), name: pushOpenedNotification, object: nil)
    }

    OnDestroy {
      NotificationCenter.default.removeObserver(self)
    }

    AsyncFunction("requestPermission") { (promise: Promise) in
      UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { granted, error in
        if let error { promise.reject(error) } else { promise.resolve(granted) }
      }
    }

    AsyncFunction("notificationsAllowed") { (promise: Promise) in
      UNUserNotificationCenter.current().getNotificationSettings { settings in
        promise.resolve(allowedStatuses.contains(settings.authorizationStatus))
      }
    }

    AsyncFunction("deviceToken") { (promise: Promise) in
      PushCenter.shared.requestToken(promise)
    }.runOnQueue(.main)

    AsyncFunction("subscriptionKeys") { (instance: String) -> [String: String] in
      let publicKey = try PushKeys.privateKey().publicKey.x963Representation
      let authSecret = try PushKeys.authSecret(for: instance)
      return ["p256dh": publicKey.base64URLEncodedString(), "auth": authSecret.base64URLEncodedString()]
    }

    Function("forgetInstance") { (instance: String) in
      try PushKeys.forget(instance: instance)
      let center = UNUserNotificationCenter.current()
      center.getDeliveredNotifications { delivered in
        center.removeDeliveredNotifications(withIdentifiers: delivered.filter { PushCenter.instance(of: $0) == instance }.map(\.request.identifier))
      }
    }

    Function("takeOpenedNotification") { PushCenter.shared.takeOpened() }

    Function("testNotification") { (instance: String) in
      let content = PushCenter.notificationContent(title: testTitle, body: testBody, path: testPath, instance: instance)
      UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: testIdentifier, content: content, trigger: nil))
    }
  }

  @objc private func handleOpened(_ notification: Notification) {
    guard let path = notification.userInfo?[pushPathKey] as? String, let instance = notification.userInfo?[pushInstanceKey] as? String else { return }
    sendEvent(event, ["type": openedType, pushPathKey: path, pushInstanceKey: instance])
  }
}
