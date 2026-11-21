package ai.caudra.quic

import java.net.InetAddress
import org.junit.Assert.assertEquals
import org.junit.Test

private const val HOME_WIFI = "home wifi"
private const val CAFE_WIFI = "cafe wifi"
private const val CELLULAR = "cellular"
private const val PREFIX = 64
private val GLOBAL: InetAddress = InetAddress.getByName("2001:db8::1")
private val LINK_LOCAL: InetAddress = InetAddress.getByName("fe80::1")
private val RENUMBERED: InetAddress = InetAddress.getByName("2001:db8::2")

/** A `LinkAddress` as Android 11 and later compares it, lifetimes and all, which a JVM test cannot build. */
private data class Lease(val address: InetAddress, val prefixLength: Int, val expiresAt: Long)

class ChangesTest {
  private fun seen(vararg states: String): List<Boolean> {
    val changes = Changes<String>()
    return states.map(changes::see)
  }

  @Test
  fun the_network_in_use_at_the_start_is_no_change() {
    assertEquals(listOf(false), seen(HOME_WIFI))
  }

  @Test
  fun the_same_network_again_is_no_change() {
    assertEquals(listOf(false, false), seen(HOME_WIFI, HOME_WIFI))
  }

  @Test
  fun another_network_of_the_same_kind_is_a_change() {
    assertEquals(listOf(false, true), seen(HOME_WIFI, CAFE_WIFI))
  }

  private fun seenAddresses(vararg leases: List<Lease>): List<Boolean> {
    val changes = Changes<Set<Pair<InetAddress, Int>>>()
    return leases.map { changes.see(addressesOf(it, Lease::address, Lease::prefixLength)) }
  }

  @Test
  fun the_same_addresses_with_renewed_lifetimes_are_no_change() {
    val advertised = listOf(Lease(GLOBAL, PREFIX, 1_000), Lease(LINK_LOCAL, PREFIX, Long.MAX_VALUE))
    val renewed = listOf(Lease(LINK_LOCAL, PREFIX, Long.MAX_VALUE), Lease(GLOBAL, PREFIX, 2_000))
    assertEquals(listOf(false, false), seenAddresses(advertised, renewed))
  }

  @Test
  fun a_new_address_or_prefix_is_a_change() {
    val advertised = listOf(Lease(GLOBAL, PREFIX, 1_000))
    assertEquals(
      listOf(false, true, true),
      seenAddresses(advertised, listOf(Lease(RENUMBERED, PREFIX, 1_000)), listOf(Lease(RENUMBERED, PREFIX + 1, 1_000))),
    )
  }

  @Test
  fun every_move_after_the_first_network_is_a_change() {
    assertEquals(listOf(false, true, true, false), seen(HOME_WIFI, CELLULAR, CAFE_WIFI, CAFE_WIFI))
  }
}
