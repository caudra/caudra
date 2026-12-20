package ai.caudra.android

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LocalNetworkTest {
    @Test fun requestAccessForLocalAddresses() {
        for (host in listOf("desk.local", "desk", "10.1.2.3", "172.31.0.5", "192.168.10.8", "fd00::7", "fe80::2")) {
            assertTrue(host, needsLocalNetwork(host))
        }
    }

    @Test fun avoidPermissionForRelayAndLoopback() {
        for (host in listOf("127.0.0.1", "::1", "localhost", "172.32.0.1", "host.d.caudra.net", "2001:db8::1")) {
            assertFalse(host, needsLocalNetwork(host))
        }
    }
}
