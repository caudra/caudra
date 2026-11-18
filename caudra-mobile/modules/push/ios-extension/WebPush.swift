import CryptoKit
import Foundation

// RFC 8188 aes128gcm header: salt (16) || rs (4) || idlen (1) || keyid (idlen).
private let saltLength = 16
private let recordSizeLength = 4
private let keyIdLengthLength = 1
/// RFC 8291 puts the sender's uncompressed P-256 public key in keyid.
private let senderKeyLength = 65
private let headerLength = saltLength + recordSizeLength + keyIdLengthLength + senderKeyLength
private let tagLength = 16
private let ikmLength = 32
private let contentKeyLength = 16
private let nonceLength = 12
/// Padding delimiter of the last (and here only) record.
private let lastRecordDelimiter: UInt8 = 2
private let keyInfoPrefix = Data("WebPush: info\0".utf8)
private let contentKeyInfo = Data("Content-Encoding: aes128gcm\0".utf8)
private let nonceInfo = Data("Content-Encoding: nonce\0".utf8)

enum WebPushError: Error {
  case header
  case padding
}

/// Decrypts a Web Push message (RFC 8291): a single aes128gcm record for this receiver's key pair and auth secret.
func decryptWebPush(_ message: Data, privateKey: P256.KeyAgreement.PrivateKey, authSecret: Data) throws -> Data {
  let bytes = [UInt8](message)
  guard bytes.count >= headerLength + tagLength, Int(bytes[saltLength + recordSizeLength]) == senderKeyLength else { throw WebPushError.header }
  let salt = Data(bytes[0..<saltLength])
  let recordSize = bytes[saltLength..<saltLength + recordSizeLength].reduce(0) { $0 << 8 | Int($1) }
  let senderKey = Data(bytes[(headerLength - senderKeyLength)..<headerLength])
  let record = Data(bytes[headerLength...])
  guard record.count <= recordSize else { throw WebPushError.header }

  let sharedSecret = try privateKey.sharedSecretFromKeyAgreement(with: P256.KeyAgreement.PublicKey(x963Representation: senderKey))
  let keyInfo = keyInfoPrefix + privateKey.publicKey.x963Representation + senderKey
  let ikm = sharedSecret.hkdfDerivedSymmetricKey(using: SHA256.self, salt: authSecret, sharedInfo: keyInfo, outputByteCount: ikmLength)
  let contentKey = HKDF<SHA256>.deriveKey(inputKeyMaterial: ikm, salt: salt, info: contentKeyInfo, outputByteCount: contentKeyLength)
  let nonce = HKDF<SHA256>.deriveKey(inputKeyMaterial: ikm, salt: salt, info: nonceInfo, outputByteCount: nonceLength).withUnsafeBytes { Data($0) }

  let sealed = try AES.GCM.SealedBox(nonce: AES.GCM.Nonce(data: nonce), ciphertext: record.dropLast(tagLength), tag: record.suffix(tagLength))
  let padded = try AES.GCM.open(sealed, using: contentKey)
  guard let delimiter = padded.lastIndex(where: { $0 != 0 }), padded[delimiter] == lastRecordDelimiter else { throw WebPushError.padding }
  return Data(padded[padded.startIndex..<delimiter])
}
