import CryptoKit
import Foundation
import Security

// Compiled into the app's push module and, copied by plugins/with-ios-push.js, into the
// Notification Service Extension, which reads the same keychain items through a shared access group.

private let service = "ai.caudra.push"
private let privateKeyAccount = "key"
private let authAccountPrefix = "auth."
private let authSecretBits = 128
private let accessGroupInfoKey = "CaudraKeychainGroup"

enum PushKeysError: Error {
  case missingAccessGroup
  case keychain(OSStatus)
}

/// The Web Push keys of this install (RFC 8291): one P-256 key pair, and an auth secret per paired
/// server, so the extension learns which server sent a push from the secret that decrypts it.
enum PushKeys {
  static func privateKey() throws -> P256.KeyAgreement.PrivateKey {
    if let stored = try storedPrivateKey() { return stored }
    let raw = try add(account: privateKeyAccount, value: P256.KeyAgreement.PrivateKey().rawRepresentation)
    return try P256.KeyAgreement.PrivateKey(rawRepresentation: raw)
  }

  static func storedPrivateKey() throws -> P256.KeyAgreement.PrivateKey? {
    try read(account: privateKeyAccount).map { try P256.KeyAgreement.PrivateKey(rawRepresentation: $0) }
  }

  static func authSecret(for instance: String) throws -> Data {
    let account = authAccountPrefix + instance
    if let stored = try read(account: account) { return stored }
    return try add(account: account, value: SymmetricKey(size: SymmetricKeySize(bitCount: authSecretBits)).withUnsafeBytes { Data($0) })
  }

  /// Every paired server's auth secret, keyed by the server's instance id.
  static func authSecrets() throws -> [String: Data] {
    var query = try baseQuery()
    query[kSecMatchLimit] = kSecMatchLimitAll
    query[kSecReturnAttributes] = true
    query[kSecReturnData] = true
    var result: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    if status == errSecItemNotFound { return [:] }
    guard status == errSecSuccess, let items = result as? [[String: Any]] else { throw PushKeysError.keychain(status) }
    var secrets: [String: Data] = [:]
    for item in items {
      guard let account = item[kSecAttrAccount as String] as? String, account.hasPrefix(authAccountPrefix), let secret = item[kSecValueData as String] as? Data else { continue }
      secrets[String(account.dropFirst(authAccountPrefix.count))] = secret
    }
    return secrets
  }

  static func forget(instance: String) throws {
    let status = SecItemDelete(try baseQuery(account: authAccountPrefix + instance) as CFDictionary)
    guard status == errSecSuccess || status == errSecItemNotFound else { throw PushKeysError.keychain(status) }
  }

  private static func baseQuery(account: String? = nil) throws -> [CFString: Any] {
    guard let group = Bundle.main.object(forInfoDictionaryKey: accessGroupInfoKey) as? String, !group.isEmpty else { throw PushKeysError.missingAccessGroup }
    var query: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccessGroup: group]
    if let account { query[kSecAttrAccount] = account }
    return query
  }

  private static func read(account: String) throws -> Data? {
    var query = try baseQuery(account: account)
    query[kSecMatchLimit] = kSecMatchLimitOne
    query[kSecReturnData] = true
    var result: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    if status == errSecItemNotFound { return nil }
    guard status == errSecSuccess, let data = result as? Data else { throw PushKeysError.keychain(status) }
    return data
  }

  /// Saves `value` unless another caller saved one first, and returns whichever is kept.
  private static func add(account: String, value: Data) throws -> Data {
    var query = try baseQuery(account: account)
    query[kSecValueData] = value
    query[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    let status = SecItemAdd(query as CFDictionary, nil)
    if status == errSecDuplicateItem, let stored = try read(account: account) { return stored }
    guard status == errSecSuccess else { throw PushKeysError.keychain(status) }
    return value
  }
}

extension Data {
  init?(base64URLEncoded text: String) {
    var base64 = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
    base64 += String(repeating: "=", count: (4 - base64.count % 4) % 4)
    self.init(base64Encoded: base64)
  }

  func base64URLEncodedString() -> String {
    base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
  }
}
