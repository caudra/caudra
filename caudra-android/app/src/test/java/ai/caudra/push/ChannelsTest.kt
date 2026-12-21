package ai.caudra.push

import org.junit.Assert.assertEquals
import org.junit.Test

private const val OWN = "ai.caudra.android.debug"
private const val NTFY = "io.heckel.ntfy"
private const val SUNUP = "org.unifiedpush.distributor.sunup"

class ChannelsTest {
  @Test
  fun google_is_offered_beside_distributors_with_play_services() {
    assertEquals(
      listOf(
        Channel(NTFY, ChannelKind.UNIFIED_PUSH, saved = true),
        Channel(OWN, ChannelKind.GOOGLE, saved = false),
      ),
      pushChannels(listOf(NTFY, OWN), OWN, NTFY, playServices = true),
    )
  }

  @Test
  fun google_is_left_out_without_play_services_even_when_saved() {
    assertEquals(
      listOf(Channel(SUNUP, ChannelKind.UNIFIED_PUSH, saved = false)),
      pushChannels(listOf(OWN, SUNUP), OWN, OWN, playServices = false),
    )
  }

  @Test
  fun a_build_without_google_push_offers_only_distributors() {
    assertEquals(
      listOf(Channel(NTFY, ChannelKind.UNIFIED_PUSH, saved = false)),
      pushChannels(listOf(NTFY), OWN, null, playServices = true),
    )
  }
}
