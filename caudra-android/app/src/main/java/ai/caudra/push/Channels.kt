package ai.caudra.push

internal const val PLAY_SERVICES = "com.google.android.gms"
internal const val GOOGLE_CHANNEL_NAME = "Google (Firebase Cloud Messaging)"

internal enum class ChannelKind(val wire: String) { GOOGLE("google"), UNIFIED_PUSH("unifiedpush") }

internal data class Channel(val id: String, val kind: ChannelKind, val saved: Boolean)

/**
 * The push channels the phone can use: each installed UnifiedPush distributor, and Google when the build holds the
 * embedded FCM distributor (listed as this app's own package) and Play services is installed and enabled. Without
 * Play services the embedded distributor never answers a registration, so it is not offered.
 */
internal fun pushChannels(distributors: List<String>, ownPackage: String, saved: String?, playServices: Boolean): List<Channel> =
  distributors
    .filter { it != ownPackage || playServices }
    .map { Channel(it, if (it == ownPackage) ChannelKind.GOOGLE else ChannelKind.UNIFIED_PUSH, it == saved) }
