package ai.caudra.android

internal fun needsLocalNetwork(host: String): Boolean {
    if (host == "localhost" || host == "::1") return false
    if (':' in host) {
        val prefix = host.substringBefore(':').toIntOrNull(16) ?: return false
        return prefix in 0xfc00..0xfdff || prefix in 0xfe80..0xfebf
    }
    val parts = host.trimEnd('.').split('.')
    if (parts.size == 1 || parts.last() == "local") return true
    if (parts.size != 4) return false
    val first = parts.first().toIntOrNull() ?: return false
    val second = parts[1].toIntOrNull() ?: return false
    return first == 10 || first == 192 && second == 168 || first == 172 && second in 16..31 ||
        first == 169 && second == 254 || first == 100 && second in 64..127
}
