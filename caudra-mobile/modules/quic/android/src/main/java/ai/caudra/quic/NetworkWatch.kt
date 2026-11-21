package ai.caudra.quic

import android.net.ConnectivityManager
import android.net.LinkAddress
import android.net.LinkProperties
import android.net.Network
import java.net.InetAddress

/** Tells which states seen are changes: any that differs from the one before, but never the first. */
internal class Changes<T> {
  private var seen: T? = null

  @Synchronized
  fun see(now: T): Boolean {
    val before = seen
    seen = now
    return before != null && before != now
  }
}

/**
 * The addresses of `links` as a move compares them: each address with its prefix length, in any order. Never
 * `LinkAddress.equals`, which on Android 11 and later compares lifetimes too, so every IPv6 router advertisement would
 * count as a move.
 */
internal fun <L> addressesOf(links: List<L>, address: (L) -> InetAddress, prefixLength: (L) -> Int): Set<Pair<InetAddress, Int>> =
  links.mapTo(HashSet()) { address(it) to prefixLength(it) }

/**
 * Calls `moved` when the phone's default network becomes another network, or
 * its addresses change, until `stop`. The network in use when it starts is no
 * change.
 */
class NetworkWatch(private val connectivity: ConnectivityManager, private val moved: () -> Unit) {
  private val changes = Changes<Pair<Network, Set<Pair<InetAddress, Int>>>>()

  private val callback = object : ConnectivityManager.NetworkCallback() {
    override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) {
      if (changes.see(network to addressesOf(properties.linkAddresses, LinkAddress::getAddress, LinkAddress::getPrefixLength))) moved()
    }
  }

  init {
    connectivity.registerDefaultNetworkCallback(callback)
  }

  fun stop() {
    connectivity.unregisterNetworkCallback(callback)
  }
}
