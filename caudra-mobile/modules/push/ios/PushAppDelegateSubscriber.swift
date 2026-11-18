import ExpoModulesCore
import UIKit
import UserNotifications

let pushOpenedNotification = Notification.Name("ai.caudra.push.opened")
let pushPathKey = "path"
let pushInstanceKey = "instance"
private let openedPathDefault = "ai.caudra.push.opened"
private let openedInstanceDefault = "ai.caudra.push.opened.instance"
/// Where the Notification Service Extension puts the decrypted push's route and server.
private let urlUserInfoKey = "url"
private let instanceUserInfoKey = "instance"

/// Hands the APNs token to whoever asked for it, and keeps a tapped notification's route for JavaScript.
final class PushCenter: NSObject, UNUserNotificationCenterDelegate {
  static let shared = PushCenter()

  /// Promises waiting for the APNs token. Touched on the main thread only.
  private var tokenWaiters: [Promise] = []

  func requestToken(_ promise: Promise) {
    tokenWaiters.append(promise)
    if tokenWaiters.count == 1 { UIApplication.shared.registerForRemoteNotifications() }
  }

  func settleToken(_ result: Result<String, Error>) {
    let waiters = tokenWaiters
    tokenWaiters = []
    for waiter in waiters {
      switch result {
      case .success(let token): waiter.resolve(token)
      case .failure(let error): waiter.reject(error)
      }
    }
  }

  /// Keeps the route until JavaScript takes it, since a cold start runs JavaScript only after the tap.
  func opened(path: String, instance: String) {
    UserDefaults.standard.set(path, forKey: openedPathDefault)
    UserDefaults.standard.set(instance, forKey: openedInstanceDefault)
    NotificationCenter.default.post(name: pushOpenedNotification, object: nil, userInfo: [pushPathKey: path, pushInstanceKey: instance])
  }

  func takeOpened() -> [String: String]? {
    let defaults = UserDefaults.standard
    guard let path = defaults.string(forKey: openedPathDefault), let instance = defaults.string(forKey: openedInstanceDefault) else { return nil }
    defaults.removeObject(forKey: openedPathDefault)
    defaults.removeObject(forKey: openedInstanceDefault)
    return [pushPathKey: path, pushInstanceKey: instance]
  }

  func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
    completionHandler([.banner, .list, .sound])
  }

  func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
    let userInfo = response.notification.request.content.userInfo
    if response.actionIdentifier == UNNotificationDefaultActionIdentifier,
       let path = userInfo[urlUserInfoKey] as? String,
       let instance = userInfo[instanceUserInfoKey] as? String {
      opened(path: path, instance: instance)
    }
    completionHandler()
  }

  static func notificationContent(title: String, body: String, path: String, instance: String) -> UNMutableNotificationContent {
    let content = UNMutableNotificationContent()
    content.title = title
    content.body = body
    content.userInfo = [urlUserInfoKey: path, instanceUserInfoKey: instance]
    return content
  }

  static func instance(of notification: UNNotification) -> String? {
    notification.request.content.userInfo[instanceUserInfoKey] as? String
  }
}

public final class PushAppDelegateSubscriber: ExpoAppDelegateSubscriber {
  public func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
    UNUserNotificationCenter.current().delegate = PushCenter.shared
    return true
  }

  public func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
    PushCenter.shared.settleToken(.success(deviceToken.map { String(format: "%02x", $0) }.joined()))
  }

  public func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
    PushCenter.shared.settleToken(.failure(error))
  }
}
